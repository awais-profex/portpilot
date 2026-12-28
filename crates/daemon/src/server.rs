use crate::rpc::{Frame, KillSignal, Request, Response};
use crate::watcher::SharedState;
use anyhow::Result;
use portpilot_core::model::PortEntry;
use std::collections::HashSet;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::broadcast;

#[cfg(unix)]
fn kill_group_or_pid(pid: u32, signal: i32) -> i32 {
    let rc = unsafe { libc::kill(-(pid as i32), signal) };
    if rc == 0 { return 0; }
    if std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
        return unsafe { libc::kill(pid as i32, signal) };
    }
    rc
}
#[cfg(not(unix))]
fn kill_group_or_pid(_pid: u32, _signal: i32) -> i32 { -1 }


async fn restart_systemd_unit(unit: &str) -> anyhow::Result<String> {
    use tokio::process::Command;
    let unit = unit.trim();
    if unit.is_empty() || unit.starts_with('-') || unit.contains('/') {
        anyhow::bail!("a valid systemd user unit name is required");
    }
    let output = Command::new("systemctl").args(["--user", "restart", unit]).output().await?;
    if output.status.success() {
        Ok(format!("restarted systemd unit '{unit}'"))
    } else {
        anyhow::bail!("systemctl --user restart failed: {}", String::from_utf8_lossy(&output.stderr).trim())
    }
}

async fn stop_docker_compose(
    project_name: &str,
    working_dir: &str,
    force: bool,
) -> anyhow::Result<String> {
    use std::path::Path;
    use tokio::process::Command;

    if working_dir.trim().is_empty() {
        anyhow::bail!("working_dir is required for docker compose down");
    }
    if !Path::new(working_dir).is_dir() {
        anyhow::bail!("working_dir does not exist: {working_dir}");
    }

    let config_files = discover_compose_config(project_name).await;
    let mut command = Command::new("docker");
    command.arg("compose");
    if let Some(files) = config_files {
        for file in files {
            command.arg("-f").arg(file);
        }
        command.args(["-p", project_name, "down"]);
    } else {
        command.args(["--project-directory", working_dir, "-p", project_name, "down"]);
    }
    if force {
        command.args(["-t", "0"]);
    }

    let output = command.output().await?;
    if output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        if stdout.trim().is_empty() {
            Ok(format!("stopped docker compose project '{project_name}'"))
        } else {
            Ok(format!("docker compose: {}", stdout.trim()))
        }
    } else {
        anyhow::bail!("docker compose down failed: {}", String::from_utf8_lossy(&output.stderr).trim())
    }
}

/// Stop one Docker container. Force mode uses docker kill (SIGKILL).
async fn stop_docker_container(name: &str, force: bool) -> anyhow::Result<String> {
    use tokio::process::Command;

    if name.trim().is_empty() {
        anyhow::bail!("container name is required");
    }
    let subcommand = if force { "kill" } else { "stop" };
    let output = Command::new("docker")
        .args([subcommand, name])
        .output()
        .await?;

    if output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        Ok(if stdout.is_empty() {
            format!("stopped container '{name}'")
        } else {
            format!("{subcommand}: {stdout}")
        })
    } else {
        anyhow::bail!("docker {subcommand} failed: {}", String::from_utf8_lossy(&output.stderr).trim())
    }
}

async fn discover_compose_config(project_name: &str) -> Option<Vec<String>> {
    use tokio::process::Command;
    let output = Command::new("docker").args(["compose", "ls", "--format", "json"]).output().await.ok()?;
    if !output.status.success() { return None; }
    let entries: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).ok()?;
    for entry in entries {
        if entry.get("Name").and_then(|value| value.as_str()) == Some(project_name) {
            if let Some(files) = entry.get("ConfigFiles").and_then(|value| value.as_str()) {
                let paths: Vec<String> = files.split(',').map(str::trim)
                    .filter(|path| !path.is_empty()).map(str::to_owned).collect();
                if !paths.is_empty() { return Some(paths); }
            }
        }
    }
    None
}

pub async fn run(socket_path: &str, state: Arc<SharedState>) -> Result<()> {
    let _ = std::fs::remove_file(socket_path);
    let listener = UnixListener::bind(socket_path)?;
    tracing::info!("daemon listening on {socket_path}");

    loop {
        let (stream, _) = listener.accept().await?;
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_client(stream, state).await {
                tracing::warn!("client error: {e}");
            }
        });
    }
}

async fn handle_client(stream: UnixStream, state: Arc<SharedState>) -> Result<()> {
    let (r, mut w) = stream.into_split();
    let mut reader = BufReader::new(r).lines();

    while let Some(line) = reader.next_line().await? {
        let frame: Frame = match serde_json::from_str(&line) {
            Ok(f) => f,
            Err(e) => {
                let resp = Frame::Response { id: 0, body: Response::err(e) };
                w.write_all(format!("{}\n", serde_json::to_string(&resp)?).as_bytes())
                    .await?;
                continue;
            }
        };

        match frame {
            Frame::Request { id, body } => {
                match body {
                    Request::Subscribe => {
                        let mut rx = state.events.subscribe();
                        // send ack first, then stream events
                        let ack = Frame::Response { id, body: Response::ok(&"subscribed") };
                        w.write_all(format!("{}\n", serde_json::to_string(&ack)?).as_bytes())
                            .await?;
                        while let Ok(ev) = rx.recv().await {
                            let f = Frame::Event(ev);
                            if w.write_all(format!("{}\n", serde_json::to_string(&f)?).as_bytes()).await.is_err()
                            {
                                break;
                            }
                        }
                        return Ok(());
                    }
                    other => {
                        let resp = dispatch(other, &state).await;
                        let frame = Frame::Response { id, body: resp };
                        w.write_all(format!("{}\n", serde_json::to_string(&frame)?).as_bytes())
                            .await?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

async fn enrich(state: &Arc<SharedState>, mut ports: Vec<PortEntry>) -> Vec<PortEntry> {
    let health = state.health.read().await;
    for p in &mut ports {
        p.health = health.get(&p.port).cloned();
    }
    ports
}

async fn enrich_tunnels(state:&Arc<SharedState>,mut ports:Vec<PortEntry>)->Vec<PortEntry>{let map=state.tunnels.read().await;for p in &mut ports{p.tunnel=map.get(&p.port).cloned()}ports}

async fn dispatch(req: Request, state: &Arc<SharedState>) -> Response {
    match req {
        Request::Ping => Response::ok(&"pong"),
        Request::ListPorts => {
            let ports = state.ports.read().await.clone();
            let ports = enrich(state, ports).await;
            let ports = enrich_tunnels(state, ports).await;
            Response::ok(&ports)
        }
        Request::Whois { port } => {
            let ports = state.ports.read().await;
            match ports.iter().find(|p| p.port == port) {
                Some(p) => {
                    let mut e = p.clone();
                    e.health = state.health.read().await.get(&port).cloned();
                    e.tunnel = state.tunnels.read().await.get(&port).cloned();
                    Response::ok(&e)
                }
                None => Response::err(format!("no listener on {port}")),
            }
        }
        Request::Kill { port, signal } => {
            let ports = state.ports.read().await;
            let Some(entry) = ports.iter().find(|p| p.port == port) else {
                return Response::err("port not found");
            };
            let Some(pid) = entry.pid else { return Response::err("no pid") };
            kill_process(pid, signal).map_or_else(
                |e| Response::err(e),
                |_| Response::ok(&format!("killed pid {pid}")),
            )
        }
        Request::Restart { .. } => Response::err("restart: Layer 1 (needs recorded command)"),
        Request::ListProjects => match state.registry.list_projects() {
            Ok(projects) => Response::ok(&projects),
            Err(e) => Response::err(e.to_string()),
        },
        Request::AssignPort { project, preferred, command } => {
            let _guard = state.assign_lock.lock().await;
            let bound: HashSet<u16> = state.ports.read().await.iter().map(|p| p.port).collect();
            match portpilot_core::assign::assign_port(
                &state.registry,
                &project,
                &bound,
                preferred,
                300,
                command,
            ) {
                Ok(info) => {
                    let _ = state.events.send(portpilot_core::model::Event::LeaseAssigned(
                        info.clone(),
                    ));
                    Response::ok(&info)
                }
                Err(e) => Response::err(e.to_string()),
            }
        }
        Request::SetExpectedPorts { project, ports, reset } => {
            if ports.iter().any(|port| *port == 0) {
                return Response::err("expected ports must be between 1 and 65535");
            }
            let _guard = state.assign_lock.lock().await;
            let registered = match state.registry.ensure_project(&project) {
                Ok(project) => project,
                Err(error) => return Response::err(format!("ensure_project: {error}")),
            };
            let before = registered.expected_ports.clone();
            let mut after = if reset { ports } else {
                let mut merged = before.clone();
                merged.extend(ports);
                merged
            };
            after.sort_unstable();
            after.dedup();

            match state.registry.set_expected_ports(&registered.id, &after) {
                Ok(()) => {
                    let added = after.iter().filter(|port| !before.contains(port)).copied().collect();
                    let removed = before.iter().filter(|port| !after.contains(port)).copied().collect();
                    tracing::info!("expected_ports updated for '{}': {:?}", registered.name, after);
                    Response::ok(&portpilot_core::model::ExpectedPortsResult { before, after, added, removed })
                }
                Err(error) => Response::err(error.to_string()),
            }
        }
        Request::RecordLeasePid { lease_id, pid } => {
            match state.registry.set_lease_pid(&lease_id, pid) {
                Ok(()) => Response::ok(&format!("pid {pid} recorded")),
                Err(e) => Response::err(e.to_string()),
            }
        }
        Request::StopLease { lease_id, force, wait_ms } => {
            let lease = match state.registry.list_leases() {
                Ok(leases) => match leases.into_iter().find(|l| l.id == lease_id) {
                    Some(lease) => lease,
                    None => return Response::err("lease not found"),
                },
                Err(e) => return Response::err(e.to_string()),
            };
            let Some(pid) = lease.pid else {
                return Response::err("lease has no recorded pid");
            };
            let project_root = match state.registry.list_projects() {
                Ok(projects) => match projects.into_iter().find(|p| p.id == lease.project_id) {
                    Some(project) => project.root,
                    None => return Response::err("lease project not found"),
                },
                Err(e) => return Response::err(e.to_string()),
            };
            let process_cwd = match std::fs::read_link(format!("/proc/{pid}/cwd")) {
                Ok(path) => path,
                Err(e) => {
                    let bound = state.ports.read().await.iter().any(|p| p.port == lease.port);
                    if !bound {
                        let _ = state.registry.delete_lease(&lease.id);
                        return Response::ok(&format!("process already exited (pid {pid})"));
                    }
                    return Response::err(format!("cannot verify pid {pid}: {e}"));
                }
            };
            let expected = std::fs::canonicalize(&project_root).unwrap_or_else(|_| std::path::PathBuf::from(&project_root));
            let actual = std::fs::canonicalize(&process_cwd).unwrap_or(process_cwd);
            if actual != expected {
                return Response::err(format!("refusing to signal pid {pid}: process cwd does not match project"));
            }

            let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
            let rc = kill_group_or_pid(pid, sig);
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                let still_bound = state.ports.read().await.iter().any(|p| p.port == lease.port);
                if still_bound {
                    return Response::err(format!("kill pid {pid} failed: {err}"));
                }
                let _ = state.registry.delete_lease(&lease.id);
                return Response::ok(&format!("process already stopped (pid {pid})"));
            }

            if wait_ms > 0 {
                let deadline = tokio::time::Instant::now()
                    + std::time::Duration::from_millis(wait_ms.min(30_000));
                loop {
                    let closed = !state.ports.read().await.iter().any(|p| p.port == lease.port);
                    if closed {
                        let _ = state.registry.delete_lease(&lease.id);
                        return Response::ok(&format!("stopped pid {pid}"));
                    }
                    if tokio::time::Instant::now() >= deadline {
                        return Response::err(format!("signal sent, but port {} is still bound after timeout", lease.port));
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }
            Response::ok(&format!("signal sent to pid {pid}"))
        }
        Request::ReleaseLease { lease_id } => {
            let port = state
                .registry
                .list_leases()
                .ok()
                .and_then(|ls| ls.into_iter().find(|l| l.id == lease_id).map(|l| l.port));
            match state.registry.delete_lease(&lease_id) {
                Ok(_) => {
                    if let Some(port) = port {
                        let _ = state.events.send(portpilot_core::model::Event::LeaseReleased {
                            lease_id,
                            port,
                        });
                    }
                    Response::ok(&"released")
                }
                Err(e) => Response::err(e.to_string()),
            }
        }
        Request::RegisterDockerLease { project, port, container_name, command } => {
            // Serialize with watcher auto-lease and other lease-creation paths.
            let _guard = state.assign_lock.lock().await;
            let registered_project = match state.registry.ensure_project(&project) {
                Ok(registered) => registered,
                Err(error) => return Response::err(format!("ensure_project: {error}")),
            };

            // A port is the unique lease key. The watcher may have won the race
            // and registered this Compose port already.
            match state.registry.list_leases() {
                Ok(existing) => {
                    if let Some(lease) = existing.into_iter().find(|lease| lease.port == port) {
                        return Response::ok(&portpilot_core::model::LeaseInfo {
                            lease_id: lease.id,
                            port,
                            project_id: registered_project.id.clone(),
                            warning: None,
                        });
                    }
                }
                Err(error) => return Response::err(format!("list leases: {error}")),
            }

            match state.registry.create_active_lease(
                &registered_project.id,
                port,
                command,
                Some(container_name.clone()),
            ) {
                Ok(lease) => {
                    let info = portpilot_core::model::LeaseInfo {
                        lease_id: lease.id,
                        port,
                        project_id: registered_project.id.clone(),
                        warning: None,
                    };
                    let _ = state.events.send(portpilot_core::model::Event::LeaseAssigned(info.clone()));
                    tracing::info!(
                        "docker lease created: port {} -> container {} (project {})",
                        port,
                        container_name,
                        registered_project.name
                    );
                    Response::ok(&info)
                }
                Err(error) => Response::err(error.to_string()),
            }
        }
        Request::StopDockerCompose { project_name, working_dir, force } => {
            match stop_docker_compose(&project_name, &working_dir, force).await {
                Ok(message) => Response::ok(&message),
                Err(error) => Response::err(error.to_string()),
            }
        }
        Request::RestartSystemdUnit { unit } => match restart_systemd_unit(&unit).await {
            Ok(message) => Response::ok(&message),
            Err(error) => Response::err(error.to_string()),
        },
        Request::StopDockerContainer { name, force } => {
            match stop_docker_container(&name, force).await {
                Ok(message) => Response::ok(&message),
                Err(error) => Response::err(error.to_string()),
            }
        }
        Request::ListEvents { limit } => match state.event_log.read_recent(limit.min(1000)) {
            Ok(events) => Response::ok(&events),
            Err(error) => Response::err(error.to_string()),
        },
        Request::ListLeases => match state.registry.list_leases() {
            Ok(leases) => Response::ok(&leases),
            Err(e) => Response::err(e.to_string()),
        },
        Request::ProbePort { port } => {
            let bind_addr = {
                let ports = state.ports.read().await;
                match ports.iter().find(|p| p.port == port) {
                    Some(p) => p.bind_addr,
                    None => return Response::err(format!("no listener on {port}")),
                }
            };
            let h = portpilot_core::health::probe(bind_addr, port, &state.probe_config).await;
            {
                let mut map = state.health.write().await;
                let changed = map.get(&port).map(|o| o.status != h.status).unwrap_or(true);
                map.insert(port, h.clone());
                drop(map);
                if changed {
                    let _ = state.events.send(portpilot_core::model::Event::HealthUpdated {
                        port,
                        health: h.clone(),
                    });
                }
            }
            Response::ok(&h)
        }
        Request::StartTunnel { port, provider } => {
            let provider=match portpilot_core::tunnel::pick_provider(provider.as_deref()){Ok(p)=>p,Err(e)=>return Response::err(e)};
            match crate::tunnel::start_tunnel(Arc::clone(state),port,provider).await{Ok(info)=>Response::ok(&info),Err(e)=>Response::err(e.to_string())}
        }
        Request::StopTunnel { port } => match crate::tunnel::stop_tunnel(Arc::clone(state),port).await{Ok(())=>Response::ok(&"stopped"),Err(e)=>Response::err(e.to_string())},
        Request::ListTunnels => {let list:Vec<portpilot_core::tunnel::TunnelInfo>=state.tunnels.read().await.values().cloned().collect();Response::ok(&list)}
        Request::Subscribe => Response::err("handled in stream"),
    }
}

fn kill_process(pid: u32, sig: KillSignal) -> Result<()> {
    let n = match sig {
        KillSignal::Term => libc::SIGTERM,
        KillSignal::Kill => libc::SIGKILL,
    };
    let rc = unsafe { libc::kill(pid as i32, n) };
    if rc == 0 {
        Ok(())
    } else {
        Err(anyhow::anyhow!("kill failed"))
    }
}
