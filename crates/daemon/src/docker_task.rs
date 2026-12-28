use crate::watcher::SharedState;
use portpilot_core::docker::{is_available, list_published, DockerInfo};
use portpilot_core::model::Event;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub async fn docker_loop(state: Arc<SharedState>, interval: Duration) {
    if !is_available() {
        tracing::info!("docker not available — docker scanner disabled");
        return;
    }
    tracing::info!("docker scanner starting (interval {:?})", interval);
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_seen: HashMap<u16, String> = HashMap::new();

    loop {
        tick.tick().await;
        match tokio::task::spawn_blocking(list_published).await {
            Ok(Ok(pairs)) => {
                let mut next: HashMap<u16, DockerInfo> = HashMap::new();
                for (port, info) in pairs {
                    next.insert(port, info);
                }
                let next_ids: HashMap<u16, String> = next.iter()
                    .map(|(port, info)| (*port, info.container_id.clone()))
                    .collect();

                for (port, info) in &next {
                    if last_seen.get(port) != Some(&info.container_id) {
                        let _ = state.events.send(Event::DockerDetected {
                            port: *port,
                            info: info.clone(),
                        });
                        tracing::info!("docker detected: port {} → {}", port, info.container_name);
                    }
                }

                // A changed container ID on the same host port is both removal
                // of the old container and detection of the replacement.
                for (port, old_id) in &last_seen {
                    if next_ids.get(port) != Some(old_id) {
                        let _ = state.events.send(Event::DockerRemoved {
                            port: *port,
                            container_id: old_id.clone(),
                        });
                        tracing::info!("docker removed: port {}", port);
                    }
                }

                *state.docker.write().await = next;
                last_seen = next_ids;
            }
            Ok(Err(error)) => {
                tracing::warn!("docker scan failed; retaining last known state: {error}");
            }
            Err(error) => {
                tracing::warn!("docker scan task failed; retaining last known state: {error}");
            }
        }
    }
}