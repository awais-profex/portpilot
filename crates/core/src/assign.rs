use crate::model::{LeaseInfo, ProjectRef};
use crate::registry::Registry;
use anyhow::{anyhow, Result};
use std::collections::HashSet;

/// Ranges: default 41000-41099, override via PORTPILOT_RANGE_* env.
pub fn default_range() -> (u16, u16) {
    let start = std::env::var("PORTPILOT_RANGE_START")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(41000);
    let end = std::env::var("PORTPILOT_RANGE_END")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(41099);
    (start, end)
}

/// Pick a free port for a project. `bound` = ports currently bound on the host,
/// `preferred` = optional hint (e.g. from `.env` or last-used).
/// Returns LeaseInfo (already persisted in registry).
pub fn assign_port(
    registry: &Registry,
    project: &ProjectRef,
    bound: &HashSet<u16>,
    preferred: Option<u16>,
    ttl_secs: i64,
    command: Option<String>,
) -> Result<LeaseInfo> {
    // Ensure project exists
    registry.ensure_project(project)?;

    // Ports already leased (pending or active)
    let leased: HashSet<u16> = registry
        .list_leases()?
        .into_iter()
        .map(|l| l.port)
        .collect();

    // Candidate order: preferred → expected_ports → range
    let existing = registry
        .get_by_root(&project.root)?
        .map(|p| p.expected_ports)
        .unwrap_or_default();
    let (start, end) = default_range();
    let mut candidates: Vec<u16> =
        Vec::with_capacity((end - start) as usize + existing.len() + 1);
    if let Some(p) = preferred {
        candidates.push(p);
    }
    candidates.extend(existing.iter().copied());
    candidates.extend(start..=end);

    let port = candidates
        .into_iter()
        .find(|p| !bound.contains(p) && !leased.contains(p))
        .ok_or_else(|| {
            anyhow!(
                "no free port in range {start}-{end} ({} bound, {} leased)",
                bound.len(),
                leased.len()
            )
        })?;

    let warning = match preferred {
        Some(pref) if pref != port => Some(format!(
            "requested port {pref} unavailable (in use or already leased), assigned {port}"
        )),
        _ => None,
    };

    let lease = registry.create_lease(&project.id, port, ttl_secs, command, None)?;
    Ok(LeaseInfo {
        lease_id: lease.id,
        port,
        project_id: project.id.clone(),
        warning,
    })
}
