use portpilot_core::model::{Event, LeaseInfo, PortEntry, ProjectRef};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "method", content = "params")]
pub enum Request {
    ListPorts,
    Whois { port: u16 },
    Kill { port: u16, signal: KillSignal },
    Restart { port: u16 },
    ListProjects,
    AssignPort {
        project: ProjectRef,
        preferred: Option<u16>,
        #[serde(default)]
        command: Option<String>,
    },
    SetExpectedPorts {
        project: ProjectRef,
        ports: Vec<u16>,
        #[serde(default)]
        reset: bool,
    },
    RecordLeasePid { lease_id: String, pid: u32 },
    StopLease { lease_id: String, force: bool, wait_ms: u64 },
    StopDockerCompose {
        project_name: String,
        working_dir: String,
        #[serde(default)]
        force: bool,
    },
    RestartSystemdUnit { unit: String },
    StopDockerContainer {
        name: String,
        #[serde(default)]
        force: bool,
    },
    RegisterDockerLease {
        project: ProjectRef,
        port: u16,
        container_name: String,
        #[serde(default)]
        command: Option<String>,
    },
    ReleaseLease { lease_id: String },
    ListLeases,
    ListEvents { limit: usize },
    ProbePort { port: u16 },
    Subscribe,
    StartTunnel { port: u16, #[serde(default)] provider: Option<String> },
    StopTunnel { port: u16 },
    ListTunnels,
    Ping,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum KillSignal { Term, Kill }

#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    pub error: Option<String>,
    pub payload: Option<serde_json::Value>,
}

// Typed helpers
impl Response {
    pub fn ok<T: Serialize>(v: &T) -> Self {
        Self { ok: true, error: None, payload: Some(serde_json::to_value(v).unwrap()) }
    }
    pub fn err(e: impl ToString) -> Self {
        Self { ok: false, error: Some(e.to_string()), payload: None }
    }
}

/// Framed messages — newline-delimited JSON. Simple, works over Unix socket AND WebSocket.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Frame {
    Request { id: u64, body: Request },
    Response { id: u64, body: Response },
    Event(Event),
}
