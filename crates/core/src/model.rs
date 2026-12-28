use crate::health::Health;
use crate::docker::DockerInfo;
use crate::systemd::SystemdInfo;
use crate::tunnel::TunnelInfo;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Protocol { Tcp, Udp }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortEntry {
    pub port: u16,
    pub pid: Option<u32>,
    pub process_name: String,
    pub bind_addr: IpAddr,
    pub protocol: Protocol,
    pub project: Option<ProjectRef>,
    pub started_at: Option<DateTime<Utc>>,
    /// Populated by daemon at read time — always `None` from the scanner.
    #[serde(default)]
    pub health: Option<Health>,
    /// Daemon-enriched: bound port without a lease (ports > 1024).
    #[serde(default)]
    pub orphan: bool,
    #[serde(default)]
    pub docker: Option<DockerInfo>,
    /// Daemon-enriched systemd user service metadata.
    #[serde(default)]
    pub systemd: Option<SystemdInfo>,
    #[serde(default)]
    pub tunnel: Option<TunnelInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectRef {
    pub id: String,          // stable uuid
    pub name: String,
    pub root: String,        // absolute path
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub root: String,
    pub expected_ports: Vec<u16>,
    pub last_command: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LeaseState {
    Pending,   // assigned, waiting for process to bind (grace window)
    Active,    // port is bound by the leased process
}

impl Default for LeaseState {
    fn default() -> Self {
        Self::Pending
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lease {
    pub id: String,
    pub project_id: String,
    pub port: u16,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub command: Option<String>,
    /// Container name when this lease tracks a Docker-published port.
    #[serde(default)]
    pub docker_container: Option<String>,
    pub state: LeaseState,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// Wire shape returned by AssignPort RPC (and future /api/assign)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseInfo {
    pub lease_id: String,
    pub port: u16,
    pub project_id: String,
    /// Set when a preferred port could not be assigned.
    #[serde(default)]
    pub warning: Option<String>,
}

/// Result of replacing or merging a project's expected port configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExpectedPortsResult {
    pub before: Vec<u16>,
    pub after: Vec<u16>,
    pub added: Vec<u16>,
    pub removed: Vec<u16>,
}

/// Events broadcast by daemon (TUI + future WebSocket clients subscribe).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Event {
    PortOpened(PortEntry),
    PortClosed { port: u16, pid: Option<u32> },
    ProjectRegistered(Project),
    LeaseAssigned(LeaseInfo),
    LeaseReleased { lease_id: String, port: u16 },
    /// Emitted when `health.status` changes (not every tick).
    HealthUpdated { port: u16, health: Health },
    /// Emitted only when a port transitions into orphan status.
    OrphanDetected { port: u16, pid: Option<u32>, process_name: String, project: Option<ProjectRef> },
    ScanTick { at: DateTime<Utc>, count: usize },
    DockerDetected { port: u16, info: DockerInfo },
    DockerRemoved { port: u16, container_id: String },
    SystemdDetected { port: u16, info: SystemdInfo },
    SystemdRemoved { port: u16, unit: String },
    TunnelStarted(TunnelInfo),
    TunnelStopped { port: u16 },
}
