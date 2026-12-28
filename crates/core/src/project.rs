use crate::model::ProjectRef;
use std::fs;
use std::path::Path;

/// Walk up from cwd looking for a project marker.
/// Layer 2 can extend this with docker-compose.yml, Cargo.toml etc.
const MARKERS: &[&str] = &[".git", "package.json", "Cargo.toml", "pyproject.toml", "go.mod", "docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml"];

pub fn project_for_path(path: &Path) -> Option<ProjectRef> {
    let root = find_project_root(path)?;
    let name = root.file_name()?.to_string_lossy().to_string();
    Some(ProjectRef {
        id: stable_id(root.to_string_lossy().as_ref()),
        name,
        root: root.to_string_lossy().to_string(),
    })
}

pub fn project_for_pid(pid: u32) -> Option<ProjectRef> {
    let cwd = fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
    project_for_path(&cwd)
}

fn find_project_root(start: &Path) -> Option<std::path::PathBuf> {
    let mut cur = start.to_path_buf();
    loop {
        if MARKERS.iter().any(|m| cur.join(m).exists()) {
            return Some(cur);
        }
        if !cur.pop() {
            return None;
        }
    }
}

/// Stable, deterministic project id (FNV-1a — independent of Rust version).
pub fn stable_id(path: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in path.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{:016x}", h)
}
