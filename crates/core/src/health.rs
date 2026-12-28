use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum HealthStatus {
    Healthy,
    Degraded,
    Unhealthy,
    Unknown,
}

impl Default for HealthStatus {
    fn default() -> Self {
        Self::Unknown
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Health {
    pub status: HealthStatus,
    pub latency_ms: Option<u64>,
    pub http_status: Option<u16>,
    pub checked_at: DateTime<Utc>,
    pub error: Option<String>,
}

impl Health {
    pub fn unknown() -> Self {
        Self {
            status: HealthStatus::Unknown,
            latency_ms: None,
            http_status: None,
            checked_at: Utc::now(),
            error: None,
        }
    }

    pub fn unhealthy(err: impl Into<String>) -> Self {
        Self {
            status: HealthStatus::Unhealthy,
            latency_ms: None,
            http_status: None,
            checked_at: Utc::now(),
            error: Some(err.into()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProbeConfig {
    pub tcp_timeout: Duration,
    pub http_timeout: Duration,
    pub http_path: String,
    pub http_host: String,
}

impl Default for ProbeConfig {
    fn default() -> Self {
        Self {
            tcp_timeout: Duration::from_secs(2),
            http_timeout: Duration::from_millis(500),
            http_path: "/".into(),
            http_host: "localhost".into(),
        }
    }
}

/// Probe a bound service.
///
/// Strategy:
///   1. TCP connect (mandatory — this decides health).
///   2. Best-effort HTTP GET on the same connection. If response starts with
///      `HTTP/`, record status code and use it for health classification.
///   3. Otherwise: TCP healthy, no HTTP info.
///
/// Non-HTTP servers (Postgres, Redis, raw TCP) safely ignore the HTTP payload
/// and either respond with garbage (→ TCP healthy) or time out (→ TCP healthy).
pub async fn probe(bind_addr: IpAddr, port: u16, cfg: &ProbeConfig) -> Health {
    let target = effective_addr(bind_addr);
    let sock = SocketAddr::new(target, port);
    let start = Instant::now();

    // --- 1. TCP connect ---
    let mut stream = match timeout(cfg.tcp_timeout, TcpStream::connect(sock)).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return Health::unhealthy(format!("tcp: {e}")),
        Err(_) => return Health::unhealthy("tcp: timeout"),
    };
    let tcp_latency = start.elapsed().as_millis() as u64;

    // --- 2. HTTP probe (best effort) ---
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: portpilot/health\r\nConnection: close\r\n\r\n",
        cfg.http_path, cfg.http_host
    );
    if stream.write_all(req.as_bytes()).await.is_ok() {
        let mut buf = [0u8; 128];
        if let Ok(Ok(n)) = timeout(cfg.http_timeout, stream.read(&mut buf)).await {
            if n > 0 {
                let s = String::from_utf8_lossy(&buf[..n]);
                if let Some(status) = parse_http_status(&s) {
                    let health = if status >= 500 {
                        HealthStatus::Degraded
                    } else {
                        HealthStatus::Healthy
                    };
                    return Health {
                        status: health,
                        latency_ms: Some(start.elapsed().as_millis() as u64),
                        http_status: Some(status),
                        checked_at: Utc::now(),
                        error: None,
                    };
                }
            }
        }
    }

    // --- 3. TCP healthy, no HTTP info ---
    Health {
        status: HealthStatus::Healthy,
        latency_ms: Some(tcp_latency),
        http_status: None,
        checked_at: Utc::now(),
        error: None,
    }
}

/// `0.0.0.0` / `::` are bind-all — probe from loopback of same family.
fn effective_addr(addr: IpAddr) -> IpAddr {
    match addr {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        other => other,
    }
}

fn parse_http_status(s: &str) -> Option<u16> {
    let line = s.lines().next()?;
    if !line.starts_with("HTTP/") {
        return None;
    }
    let mut it = line.split_whitespace();
    it.next()?; // HTTP/1.1
    it.next()?.parse().ok() // 200
}
