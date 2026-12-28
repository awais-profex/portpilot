use crate::watcher::SharedState;
use portpilot_core::health::probe;
use portpilot_core::model::Event;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

/// Probe every bound port on an interval, concurrency-limited.
/// Emits `HealthUpdated` only on status change (latency refresh via client poll).
pub async fn health_loop(state: Arc<SharedState>, interval: Duration) {
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let sem = Arc::new(Semaphore::new(16));
    let mut last_status: HashMap<u16, portpilot_core::health::HealthStatus> = HashMap::new();

    loop {
        tick.tick().await;

        let ports = state.ports.read().await.clone();
        if ports.is_empty() {
            continue;
        }

        let mut handles = Vec::with_capacity(ports.len());
        for p in ports {
            let st = Arc::clone(&state);
            let sem = Arc::clone(&sem);
            handles.push(tokio::spawn(async move {
                let _permit = sem.acquire().await.unwrap();
                let h = probe(p.bind_addr, p.port, &st.probe_config).await;
                (p.port, h)
            }));
        }

        for h in handles {
            if let Ok((port, health)) = h.await {
                {
                    let mut map = state.health.write().await;
                    map.insert(port, health.clone());
                }
                let prev = last_status.get(&port).cloned();
                if prev.as_ref() != Some(&health.status) {
                    last_status.insert(port, health.status.clone());
                    let _ = state.events.send(Event::HealthUpdated { port, health });
                }
            }
        }

        // Drop health for closed ports
        let current: HashSet<u16> = state.ports.read().await.iter().map(|p| p.port).collect();
        state.health.write().await.retain(|k, _| current.contains(k));
        last_status.retain(|k, _| current.contains(k));
    }
}
