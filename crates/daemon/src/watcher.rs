// crates/daemon/src/watcher.rs
use anyhow::Result;
use portpilot_core::health::{Health, ProbeConfig};
use portpilot_core::docker::DockerInfo;
use portpilot_core::model::{Event, LeaseState};
use portpilot_core::project::{project_for_pid, stable_id};
use portpilot_core::scanner::{procfs::ProcfsScanner, PortScanner};
use portpilot_core::Registry;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex, RwLock};

pub struct SharedState {
    pub ports: RwLock<Vec<portpilot_core::model::PortEntry>>,
    pub events: broadcast::Sender<Event>,
    pub registry: Arc<Registry>,
    pub assign_lock: Mutex<()>,
    pub health: RwLock<HashMap<u16, Health>>,
    pub probe_config: ProbeConfig,
    pub orphans: RwLock<HashMap<u16, Option<u32>>>,
    pub event_log: Arc<portpilot_core::events::EventLog>,
    pub docker: RwLock<HashMap<u16, DockerInfo>>,
}

pub async fn watch_loop(state: Arc<SharedState>, interval_ms: u64) {
    let scanner = ProcfsScanner;
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(interval_ms));
    loop {
        tick.tick().await;
        match scanner.scan() {
            Ok(mut entries) => {
                // enrich with project mapping + persist new projects
                for e in &mut entries {
                    if let Some(pid) = e.pid {
                        if let Some(proj) = project_for_pid(pid) {
                            if let Err(err) = state.registry.ensure_project(&proj) {
                                tracing::warn!("registry: {err}");
                            }
                            e.project = Some(proj);
                        }
                    }
                }
                // Enrich procfs entries and synthesize entries when Docker's published
                // port is not represented by a visible docker-proxy socket.
                let docker_map = state.docker.read().await.clone();
                let mut present: HashSet<u16> = entries.iter().map(|entry| entry.port).collect();
                for entry in &mut entries {
                    if let Some(info) = docker_map.get(&entry.port) {
                        entry.process_name = info.container_name.clone();
                        entry.protocol = info.protocol.clone();
                        if let (Some(wd), Some(project_name)) = (&info.working_dir, &info.compose_project) {
                            let project = portpilot_core::model::ProjectRef {
                                id: format!("docker:{}", stable_id(&format!("{}:{}", wd, project_name))),
                                name: project_name.clone(),
                                root: wd.clone(),
                            };
                            if let Err(error) = state.registry.ensure_project(&project) {
                                tracing::debug!("registry docker project: {error}");
                            }
                            entry.project = Some(project);
                        }
                        entry.docker = Some(info.clone());
                    }
                }
                for (port, info) in &docker_map {
                    if present.insert(*port) {
                        let project = match (&info.working_dir, &info.compose_project) {
                            (Some(wd), Some(project_name)) => {
                                let project = portpilot_core::model::ProjectRef {
                                    id: format!("docker:{}", stable_id(&format!("{}:{}", wd, project_name))),
                                    name: project_name.clone(),
                                    root: wd.clone(),
                                };
                                if let Err(error) = state.registry.ensure_project(&project) {
                                    tracing::debug!("registry docker project: {error}");
                                }
                                Some(project)
                            },
                            _ => None,
                        };
                        entries.push(portpilot_core::model::PortEntry {
                            port: *port,
                            pid: None,
                            process_name: info.container_name.clone(),
                            bind_addr: std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
                            protocol: info.protocol.clone(),
                            project,
                            started_at: None,
                            health: None,
                            orphan: false,
                            docker: Some(info.clone()),
                        });
                    }
                }
                // Detect ports without a lease. If the registry query fails,
                // skip this tick rather than reporting false-positive orphans.
                let lease_ports = match state.registry.list_leases() {
                    Ok(leases) => Some(leases.into_iter().map(|lease| lease.port).collect::<HashSet<u16>>()),
                    Err(error) => {
                        tracing::warn!("orphan detection skipped; lease query failed: {error}");
                        None
                    }
                };
                let prev_orphans = state.orphans.read().await.clone();
                let mut next_orphans = HashMap::new();
                let registry_available = lease_ports.is_some();
                if let Some(lease_ports) = lease_ports {
                    for entry in &mut entries {
                        entry.orphan = entry.port > 1024 && !lease_ports.contains(&entry.port) && entry.docker.is_none();
                        if entry.orphan { next_orphans.insert(entry.port, entry.pid); }
                    }
                }

                let prev = state.ports.read().await.clone();
                emit_diff(&state.events, &prev, &entries);

                for entry in &entries {
                    if entry.orphan && prev_orphans.get(&entry.port) != Some(&entry.pid) {
                        let _ = state.events.send(Event::OrphanDetected {
                            port: entry.port, pid: entry.pid,
                            process_name: entry.process_name.clone(),
                            project: entry.project.clone(),
                        });
                        tracing::info!("orphan detected: port {} ({}) pid={:?}", entry.port, entry.process_name, entry.pid);
                    }
                }

                if registry_available { *state.orphans.write().await = next_orphans; }
                let scanned_count = entries.len();
                *state.ports.write().await = entries;
                let _ = state.events.send(Event::ScanTick { at: chrono::Utc::now(), count: scanned_count });

                let bound: HashSet<u16> = state.ports.read().await.iter().map(|p| p.port).collect();
                reap_leases(&state, &bound).await;
            }
            Err(e) => tracing::warn!("scan failed: {e}"),
        }
    }
}

fn emit_diff(
    tx: &broadcast::Sender<Event>,
    prev: &[portpilot_core::model::PortEntry],
    next: &[portpilot_core::model::PortEntry],
) {
    for p in next {
        if !prev.iter().any(|x| x.port == p.port && x.pid == p.pid) {
            let _ = tx.send(Event::PortOpened(p.clone()));
        }
    }
    for p in prev {
        if !next.iter().any(|x| x.port == p.port && x.pid == p.pid) {
            let _ = tx.send(Event::PortClosed { port: p.port, pid: p.pid });
        }
    }
}

/// Lease reaper: promote Pending→Active when the port is bound; release leases
/// that were never bound within the grace window, or whose port has closed.
async fn reap_leases(state: &Arc<SharedState>, bound: &HashSet<u16>) {
    let now = chrono::Utc::now();
    let Ok(leases) = state.registry.list_leases() else {
        return;
    };

    for lease in leases {
        let is_bound = bound.contains(&lease.port);
        match lease.state {
            LeaseState::Pending => {
                if is_bound {
                    // Process bound its port → promote to Active
                    if state
                        .registry
                        .set_lease_state(&lease.id, &LeaseState::Active)
                        .is_ok()
                    {
                        tracing::info!(
                            "lease {} → active (port {} bound)",
                            lease.id,
                            lease.port
                        );
                        // Immediate probe so the UIs see health right away
                        let st = Arc::clone(state);
                        let p = lease.port;
                        let cfg = state.probe_config.clone();
                        tokio::spawn(async move {
                            let bind_addr = match st.ports.read().await.iter().find(|x| x.port == p) {
                                Some(e) => e.bind_addr,
                                None => return,
                            };
                            let h = portpilot_core::health::probe(bind_addr, p, &cfg).await;
                            let mut map = st.health.write().await;
                            let changed = map.get(&p).map(|old| old.status != h.status).unwrap_or(true);
                            map.insert(p, h.clone());
                            drop(map);
                            if changed {
                                let _ = st.events.send(Event::HealthUpdated { port: p, health: h });
                            }
                        });
                    }
                } else if (now - lease.created_at).num_seconds() > 120 {
                    // Never bound within grace window → release
                    if state.registry.delete_lease(&lease.id).is_ok() {
                        let _ = state.events.send(Event::LeaseReleased {
                            lease_id: lease.id.clone(),
                            port: lease.port,
                        });
                        tracing::info!(
                            "lease {} expired (never bound, port {})",
                            lease.id,
                            lease.port
                        );
                    }
                }
            }
            LeaseState::Active => {
                if !is_bound {
                    // Port closed → release
                    if state.registry.delete_lease(&lease.id).is_ok() {
                        let _ = state.events.send(Event::LeaseReleased {
                            lease_id: lease.id.clone(),
                            port: lease.port,
                        });
                        tracing::info!(
                            "lease {} released (port {} closed)",
                            lease.id,
                            lease.port
                        );
                    }
                }
            }
        }
    }
}
