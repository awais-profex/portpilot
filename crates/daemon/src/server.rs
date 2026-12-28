use crate::rpc::{Frame, KillSignal, Request, Response};
use crate::watcher::SharedState;
use anyhow::Result;
use portpilot_core::model::PortEntry;
use std::collections::HashSet;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::broadcast;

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

async fn dispatch(req: Request, state: &Arc<SharedState>) -> Response {
    match req {
        Request::Ping => Response::ok(&"pong"),
        Request::ListPorts => {
            let ports = state.ports.read().await.clone();
            let ports = enrich(state, ports).await;
            Response::ok(&ports)
        }
        Request::Whois { port } => {
            let ports = state.ports.read().await;
            match ports.iter().find(|p| p.port == port) {
                Some(p) => {
                    let mut e = p.clone();
                    e.health = state.health.read().await.get(&port).cloned();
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
        Request::AssignPort { project, preferred } => {
            let bound: HashSet<u16> = state
                .ports
                .read()
                .await
                .iter()
                .map(|p| p.port)
                .collect();
            let _guard = state.assign_lock.lock().await;
            // re-read bound inside the lock to avoid stale snapshot
            let bound: HashSet<u16> = state
                .ports
                .read()
                .await
                .iter()
                .map(|p| p.port)
                .collect();
            match portpilot_core::assign::assign_port(
                &state.registry,
                &project,
                &bound,
                preferred,
                300, // 5-min pending TTL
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
