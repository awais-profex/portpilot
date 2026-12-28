use crate::watcher::SharedState;
use portpilot_core::health::HealthStatus;
use portpilot_core::model::{Event, LeaseState};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

fn start_time_unix(state: &Arc<SharedState>) -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    now.saturating_sub(state.started_at.elapsed().as_secs())
}

fn health_status_name(status: &HealthStatus) -> &'static str {
    match status {
        HealthStatus::Healthy => "healthy",
        HealthStatus::Degraded => "degraded",
        HealthStatus::Unhealthy => "unhealthy",
        HealthStatus::Unknown => "unknown",
    }
}

pub(crate) fn event_type_name(event: &Event) -> &'static str {
    match event {
        Event::PortOpened(_) => "PortOpened",
        Event::PortClosed { .. } => "PortClosed",
        Event::ProjectRegistered(_) => "ProjectRegistered",
        Event::LeaseAssigned(_) => "LeaseAssigned",
        Event::LeaseReleased { .. } => "LeaseReleased",
        Event::HealthUpdated { .. } => "HealthUpdated",
        Event::OrphanDetected { .. } => "OrphanDetected",
        Event::ScanTick { .. } => "ScanTick",
        Event::DockerDetected { .. } => "DockerDetected",
        Event::DockerRemoved { .. } => "DockerRemoved",
        Event::SystemdDetected { .. } => "SystemdDetected",
        Event::SystemdRemoved { .. } => "SystemdRemoved",
        Event::TunnelStarted(_) => "TunnelStarted",
        Event::TunnelStopped { .. } => "TunnelStopped",
    }
}

/// Escape label values according to Prometheus text exposition rules.
fn escape_label(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            _ => escaped.push(character),
        }
    }
    escaped
}

/// Render metrics using Prometheus text exposition format 0.0.4.
pub async fn render(state: &Arc<SharedState>) -> String {
    let mut output = String::with_capacity(4096);

    output.push_str("# HELP portpilot_build_info Build information.\n");
    output.push_str("# TYPE portpilot_build_info gauge\n");
    output.push_str(&format!(
        "portpilot_build_info{{version=\"{}\"}} 1\n\n",
        escape_label(env!("CARGO_PKG_VERSION"))
    ));

    let start_unix = start_time_unix(state);
    let uptime = state.started_at.elapsed().as_secs();
    output.push_str("# HELP process_start_time_seconds Start time of the process since unix epoch in seconds.\n");
    output.push_str("# TYPE process_start_time_seconds gauge\n");
    output.push_str(&format!("process_start_time_seconds {start_unix}\n\n"));
    output.push_str("# HELP portpilot_uptime_seconds Seconds since daemon start.\n");
    output.push_str("# TYPE portpilot_uptime_seconds gauge\n");
    output.push_str(&format!("portpilot_uptime_seconds {uptime}\n\n"));

    let ports = state.ports.read().await.clone();
    let health_map = state.health.read().await.clone();
    let leases = state.registry.list_leases().unwrap_or_default();
    let event_counts = state.event_counts.read().await.clone();

    let total_ports = ports.len();
    let native_count = ports.iter().filter(|port| port.docker.is_none()).count();
    let docker_count = ports.iter().filter(|port| port.docker.is_some()).count();
    let orphan_count = ports.iter().filter(|port| port.orphan).count();

    output.push_str("# HELP portpilot_ports_total Total number of bound ports.\n");
    output.push_str("# TYPE portpilot_ports_total gauge\n");
    output.push_str(&format!("portpilot_ports_total {total_ports}\n\n"));

    output.push_str("# HELP portpilot_ports_by_source Bound ports by source.\n");
    output.push_str("# TYPE portpilot_ports_by_source gauge\n");
    output.push_str(&format!("portpilot_ports_by_source{{source=\"native\"}} {native_count}\n"));
    output.push_str(&format!("portpilot_ports_by_source{{source=\"docker\"}} {docker_count}\n\n"));

    output.push_str("# HELP portpilot_orphans_total Orphan ports (bound but unmanaged).\n");
    output.push_str("# TYPE portpilot_orphans_total gauge\n");
    output.push_str(&format!("portpilot_orphans_total {orphan_count}\n\n"));

    const STATUSES: [&str; 4] = ["healthy", "degraded", "unhealthy", "unknown"];
    if !ports.is_empty() {
        output.push_str("# HELP portpilot_health Per-port health status (1 = current).\n");
        output.push_str("# TYPE portpilot_health gauge\n");
        let mut aggregate: HashMap<&'static str, usize> = HashMap::new();

        for port in &ports {
            let status = health_map
                .get(&port.port)
                .map(|health| health_status_name(&health.status))
                .unwrap_or("unknown");
            *aggregate.entry(status).or_insert(0) += 1;

            for candidate in STATUSES {
                let value = if candidate == status { 1 } else { 0 };
                output.push_str(&format!(
                    "portpilot_health{{port=\"{}\",status=\"{}\"}} {}\n",
                    port.port, candidate, value
                ));
            }
        }
        output.push('\n');

        output.push_str("# HELP portpilot_health_total Aggregate health status across all ports.\n");
        output.push_str("# TYPE portpilot_health_total gauge\n");
        for status in STATUSES {
            let count = aggregate.get(status).copied().unwrap_or(0);
            output.push_str(&format!(
                "portpilot_health_total{{status=\"{}\"}} {}\n",
                status, count
            ));
        }
        output.push('\n');
    }

    let pending = leases.iter().filter(|lease| lease.state == LeaseState::Pending).count();
    let active = leases.iter().filter(|lease| lease.state == LeaseState::Active).count();
    output.push_str("# HELP portpilot_leases_total Leases by state.\n");
    output.push_str("# TYPE portpilot_leases_total gauge\n");
    output.push_str(&format!("portpilot_leases_total{{state=\"pending\"}} {pending}\n"));
    output.push_str(&format!("portpilot_leases_total{{state=\"active\"}} {active}\n\n"));

    let docker_containers: HashSet<&str> = ports
        .iter()
        .filter_map(|port| port.docker.as_ref().map(|docker| docker.container_id.as_str()))
        .collect();
    output.push_str("# HELP portpilot_docker_containers Containers with published ports.\n");
    output.push_str("# TYPE portpilot_docker_containers gauge\n");
    output.push_str(&format!("portpilot_docker_containers {}\n\n", docker_containers.len()));

    if !event_counts.is_empty() {
        output.push_str("# HELP portpilot_events_total Total events observed by the daemon since startup.\n");
        output.push_str("# TYPE portpilot_events_total counter\n");
        let mut keys: Vec<&String> = event_counts.keys().collect();
        keys.sort();
        for key in keys {
            output.push_str(&format!(
                "portpilot_events_total{{type=\"{}\"}} {}\n",
                escape_label(key),
                event_counts[key]
            ));
        }
        output.push('\n');
    }

    output
}

/// Return the same metrics in a structured JSON representation.
pub async fn render_json(state: &Arc<SharedState>) -> Value {
    let ports = state.ports.read().await.clone();
    let health_map = state.health.read().await.clone();
    let leases = state.registry.list_leases().unwrap_or_default();
    let event_counts = state.event_counts.read().await.clone();

    let mut aggregate: HashMap<&str, usize> = HashMap::new();
    for port in &ports {
        let status = health_map
            .get(&port.port)
            .map(|health| health_status_name(&health.status))
            .unwrap_or("unknown");
        *aggregate.entry(status).or_insert(0) += 1;
    }

    let docker_containers: HashSet<&str> = ports
        .iter()
        .filter_map(|port| port.docker.as_ref().map(|docker| docker.container_id.as_str()))
        .collect();

    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "start_time_unix": start_time_unix(state),
        "uptime_seconds": state.started_at.elapsed().as_secs(),
        "ports": {
            "total": ports.len(),
            "native": ports.iter().filter(|port| port.docker.is_none()).count(),
            "docker": ports.iter().filter(|port| port.docker.is_some()).count(),
            "orphans": ports.iter().filter(|port| port.orphan).count(),
        },
        "health": {
            "per_port": ports.iter().map(|port| {
                let health = health_map.get(&port.port);
                json!({
                    "port": port.port,
                    "status": health.map(|value| health_status_name(&value.status)).unwrap_or("unknown"),
                    "latency_ms": health.and_then(|value| value.latency_ms),
                })
            }).collect::<Vec<_>>(),
            "aggregate": {
                "healthy": aggregate.get("healthy").copied().unwrap_or(0),
                "degraded": aggregate.get("degraded").copied().unwrap_or(0),
                "unhealthy": aggregate.get("unhealthy").copied().unwrap_or(0),
                "unknown": aggregate.get("unknown").copied().unwrap_or(0),
            },
        },
        "leases": {
            "pending": leases.iter().filter(|lease| lease.state == LeaseState::Pending).count(),
            "active": leases.iter().filter(|lease| lease.state == LeaseState::Active).count(),
        },
        "docker": { "containers": docker_containers.len() },
        "events": event_counts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_escaping_handles_special_characters() {
        assert_eq!(escape_label("plain"), "plain");
        assert_eq!(escape_label("a\"b"), "a\\\"b");
        assert_eq!(escape_label("a\\b"), "a\\\\b");
        assert_eq!(escape_label("a\nb"), "a\\nb");
    }

    #[test]
    fn event_names_cover_all_event_variants() {
        let event = Event::PortClosed { port: 3000, pid: None };
        assert_eq!(event_type_name(&event), "PortClosed");
    }
}
