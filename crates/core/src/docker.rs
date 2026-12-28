use crate::model::Protocol;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DockerInfo {
    pub container_id: String,
    pub container_name: String,
    pub image: String,
    pub container_port: u16,
    pub protocol: Protocol,
    #[serde(default)]
    pub compose_project: Option<String>,
    #[serde(default)]
    pub compose_service: Option<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
}

static AVAILABLE: OnceLock<bool> = OnceLock::new();

pub fn is_available() -> bool {
    *AVAILABLE.get_or_init(|| {
        Command::new("docker")
            .args(["version", "--format", "{{.Server.Version}}"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    })
}

pub fn list_published() -> Result<Vec<(u16, DockerInfo)>> {
    if !is_available() {
        return Ok(Vec::new());
    }
    let output = Command::new("docker")
        .args(["ps", "--format", "{{json .}}"])
        .output()?;
    if !output.status.success() {
        anyhow::bail!("docker ps failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }

    let mut out = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let id = value["ID"].as_str().unwrap_or("").to_string();
        let name = value["Names"].as_str().unwrap_or("").to_string();
        let image = value["Image"].as_str().unwrap_or("").to_string();
        let labels = parse_labels(value["Labels"].as_str().unwrap_or(""));
        let compose_project = labels.get("com.docker.compose.project").cloned();
        let compose_service = labels.get("com.docker.compose.service").cloned();
        let working_dir = labels.get("com.docker.compose.project.working_dir").cloned();

        for (host_port, container_port, protocol) in parse_ports_field(value["Ports"].as_str().unwrap_or("")) {
            out.push((host_port, DockerInfo {
                container_id: id.clone(),
                container_name: name.clone(),
                image: image.clone(),
                container_port,
                protocol,
                compose_project: compose_project.clone(),
                compose_service: compose_service.clone(),
                working_dir: working_dir.clone(),
            }));
        }
    }
    Ok(out)
}

fn parse_labels(input: &str) -> HashMap<String, String> {
    let mut labels = HashMap::new();
    for part in input.split(',') {
        if let Some((key, value)) = part.split_once('=') {
            labels.insert(key.to_string(), value.to_string());
        }
    }
    labels
}

fn parse_ports_field(input: &str) -> Vec<(u16, u16, Protocol)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for entry in input.split(',').map(str::trim) {
        let Some((host, container)) = entry.split_once("->") else { continue };
        let host_port = host.rsplit(':').next().and_then(|value| value.parse::<u16>().ok());
        let (container, proto) = container.split_once('/').unwrap_or((container, "tcp"));
        let container_port = container.parse::<u16>().ok();
        let protocol = if proto == "udp" { Protocol::Udp } else { Protocol::Tcp };
        if let (Some(host_port), Some(container_port)) = (host_port, container_port) {
            if seen.insert(host_port) {
                out.push((host_port, container_port, protocol));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_port() {
        assert_eq!(parse_ports_field("0.0.0.0:8080->80/tcp"), vec![(8080, 80, Protocol::Tcp)]);
    }

    #[test]
    fn dedupes_ipv4_ipv6() {
        assert_eq!(parse_ports_field("0.0.0.0:8080->80/tcp, :::8080->80/tcp").len(), 1);
    }

    #[test]
    fn parses_multiple_protocols() {
        assert_eq!(parse_ports_field("0.0.0.0:8080->80/tcp, 0.0.0.0:9000->9000/udp"),
            vec![(8080, 80, Protocol::Tcp), (9000, 9000, Protocol::Udp)]);
    }

    #[test]
    fn ignores_unpublished_ports() {
        assert!(parse_ports_field("80/tcp").is_empty());
    }

    #[test]
    fn parses_compose_labels() {
        let labels = parse_labels("com.docker.compose.project=myapp,com.docker.compose.service=web");
        assert_eq!(labels.get("com.docker.compose.project").map(String::as_str), Some("myapp"));
    }
}