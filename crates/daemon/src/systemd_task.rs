use crate::watcher::SharedState;
use portpilot_core::model::Event;
use portpilot_core::systemd::{is_available, list_running_user_units, show_unit, SystemdInfo};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub async fn systemd_loop(state: Arc<SharedState>, interval: Duration) {
    if !is_available() {
        tracing::info!("systemd user manager not available — systemd scanner disabled");
        return;
    }
    tracing::info!("systemd scanner starting (interval {:?})", interval);
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_seen: HashMap<String, u16> = HashMap::new();

    loop {
        tick.tick().await;
        let units = match list_running_user_units() {
            Ok(units) => units,
            Err(error) => { tracing::warn!("systemd scan failed: {error}"); continue; }
        };
        let pid_to_port: HashMap<u32, u16> = state.ports.read().await.iter()
            .filter_map(|port| port.pid.map(|pid| (pid, port.port))).collect();
        let mut next: HashMap<u16, SystemdInfo> = HashMap::new();
        let mut next_units: HashMap<String, u16> = HashMap::new();

        for (unit, pid) in units {
            if let Some(&port) = pid_to_port.get(&pid) {
                if let Some(info) = show_unit(&unit) {
                    next.insert(port, info);
                    next_units.insert(unit, port);
                }
            }
        }
        for (port, info) in &next {
            if last_seen.get(&info.unit) != Some(port) {
                let _ = state.events.send(Event::SystemdDetected { port: *port, info: info.clone() });
                tracing::info!("systemd detected: port {} → {} ({})", port, info.unit, info.active_state);
            }
        }
        for (unit, port) in &last_seen {
            if next_units.get(unit) != Some(port) {
                let _ = state.events.send(Event::SystemdRemoved { port: *port, unit: unit.clone() });
                tracing::info!("systemd removed: unit {} (port {})", unit, port);
            }
        }
        *state.systemd.write().await = next;
        last_seen = next_units;
    }
}
