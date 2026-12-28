use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SystemdInfo {
    pub unit: String,
    pub active_state: String,
    #[serde(default)]
    pub sub_state: String,
    #[serde(default)]
    pub fragment_path: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

static AVAILABLE: OnceLock<bool> = OnceLock::new();

/// Check once whether the systemd user manager is reachable.
pub fn is_available() -> bool {
    *AVAILABLE.get_or_init(|| {
        Command::new("systemctl")
            .args(["--user", "is-system-running"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success() || status.code() == Some(1))
            .unwrap_or(false)
    })
}

/// Return running user service units with a non-zero MainPID.
pub fn list_running_user_units() -> anyhow::Result<Vec<(String, u32)>> {
    if !is_available() { return Ok(Vec::new()); }
    let output = Command::new("systemctl")
        .args(["--user", "list-units", "--type=service", "--state=running",
            "--no-legend", "--no-pager", "--plain"])
        .output()?;
    if !output.status.success() {
        anyhow::bail!("systemctl --user list-units failed: {}",
            String::from_utf8_lossy(&output.stderr).trim());
    }
    let mut units = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some(unit) = line.split_whitespace().next() else { continue };
        if !unit.ends_with(".service") || unit.starts_with("systemd-")
            || matches!(unit, "dbus.service" | "pipewire.service") { continue; }
        let pid_output = Command::new("systemctl")
            .args(["--user", "show", unit, "-p", "MainPID", "--value"]).output()?;
        if !pid_output.status.success() { continue; }
        if let Ok(pid) = String::from_utf8_lossy(&pid_output.stdout).trim().parse::<u32>() {
            if pid > 0 { units.push((unit.to_owned(), pid)); }
        }
    }
    Ok(units)
}

/// Read descriptive properties for a user unit.
pub fn show_unit(unit: &str) -> Option<SystemdInfo> {
    if unit.is_empty() || unit.starts_with('-') || unit.contains('/') { return None; }
    let output = Command::new("systemctl")
        .args(["--user", "show", unit, "-p", "ActiveState,SubState,FragmentPath,Description"])
        .output().ok()?;
    if !output.status.success() { return None; }
    let mut properties: HashMap<&str, String> = HashMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some((key, value)) = line.split_once('=') {
            properties.insert(key.trim(), value.trim().to_owned());
        }
    }
    Some(SystemdInfo {
        unit: unit.to_owned(),
        active_state: properties.get("ActiveState").cloned().unwrap_or_default(),
        sub_state: properties.get("SubState").cloned().unwrap_or_default(),
        fragment_path: properties.get("FragmentPath").cloned().filter(|v| !v.is_empty()),
        description: properties.get("Description").cloned().filter(|v| !v.is_empty()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn info_serializes_roundtrip() {
        let info = SystemdInfo {
            unit: "myapp.service".into(), active_state: "active".into(), sub_state: "running".into(),
            fragment_path: Some("/home/test/.config/systemd/user/myapp.service".into()),
            description: Some("My API Server".into()),
        };
        let encoded = serde_json::to_string(&info).unwrap();
        assert_eq!(serde_json::from_str::<SystemdInfo>(&encoded).unwrap(), info);
    }
}
