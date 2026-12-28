use crate::client::{Client, rpc::{KillSignal, Request}};
use portpilot_core::health::{Health, HealthStatus};
use portpilot_core::model::{LeaseInfo, ProjectRef};
use portpilot_core::project::project_for_path;
use anyhow::{anyhow, Result};
use tokio::process::Command;
use std::time::Duration;

pub async fn list(port_filter: Option<u16>) -> Result<()> {
    let c = Client::new();
    let resp = c.call(Request::ListPorts).await?;
    if !resp.ok { anyhow::bail!(resp.error.unwrap_or_default()); }
    let ports: Vec<portpilot_core::model::PortEntry> =
        serde_json::from_value(resp.payload.unwrap())?;

    println!(
        "{:<6} {:<10} {:<8} {:<15} {:<15} {:<10}",
        "PORT", "PROCESS", "PID", "BIND", "PROJECT", "HEALTH"
    );
    for p in ports {
        if port_filter.map_or(true, |f| f == p.port) {
            println!(
                "{:<6} {:<10} {:<8} {:<15} {:<15} {:<10}",
                p.port,
                truncate(&p.process_name, 10),
                p.pid.map(|x| x.to_string()).unwrap_or("-".into()),
                p.bind_addr,
                truncate(p.project.as_ref().map(|x| x.name.as_str()).unwrap_or("-"), 15),
                fmt_health(p.health.as_ref()),
            );
        }
    }
    Ok(())
}

pub async fn whois(port: u16) -> Result<()> {
    let c = Client::new();
    let resp = c.call(Request::Whois { port }).await?;
    if !resp.ok { anyhow::bail!(resp.error.unwrap_or_default()); }
    println!("{}", serde_json::to_string_pretty(&resp.payload)?);
    Ok(())
}

pub async fn kill(port: u16, force: bool) -> Result<()> {
    let c = Client::new();
    let resp = c.call(Request::Kill {
        port,
        signal: if force { KillSignal::Kill } else { KillSignal::Term },
    }).await?;
    if resp.ok { println!("✓ sent"); } else { anyhow::bail!(resp.error.unwrap_or_default()); }
    Ok(())
}

/// `portpilot run -- <command>` — auto-assign a port, inject it via env, spawn the command.
pub async fn run(cmd: Vec<String>) -> Result<()> {
    if cmd.is_empty() {
        anyhow::bail!("usage: portpilot run -- <command>");
    }

    let cwd = std::env::current_dir()?;
    let project: ProjectRef = project_for_path(&cwd)
        .ok_or_else(|| anyhow!("no project marker (.git, package.json, Cargo.toml, …) above {}", cwd.display()))?;

    let client = Client::new();

    // 1. Ask daemon for a port
    let resp = client
        .call(Request::AssignPort {
            project: project.clone(),
            preferred: None,
        })
        .await?;
    if !resp.ok {
        anyhow::bail!("assign failed: {}", resp.error.unwrap_or_default());
    }
    let lease: LeaseInfo = serde_json::from_value(resp.payload.unwrap())?;

    eprintln!("[portpilot] project={} port={} lease={}", project.name, lease.port, lease.lease_id);
    eprintln!("[portpilot] running: {}", cmd.join(" "));

    // 2. Spawn child with injected env
    let mut child = Command::new(&cmd[0])
        .args(&cmd[1..])
        .env("PORT", lease.port.to_string())
        .env("PORTPILOT_PORT", lease.port.to_string())
        .env("PORTPILOT_PROJECT", &project.name)
        .env("PORTPILOT_LEASE", &lease.lease_id)
        .spawn()?;

    // 3. Wait for child exit — graceful Ctrl-C, escalate to SIGKILL on second Ctrl-C or 5s timeout
    let status = wait_for_child(&mut child).await?;

    // 4. Best-effort lease release. If we crash before this, daemon's reaper handles it
    //    (either via pending-TTL or via port-close detection).
    let _ = client.call(Request::ReleaseLease { lease_id: lease.lease_id }).await;

    eprintln!("[portpilot] child exited with {:?}", status.code());
    std::process::exit(status.code().unwrap_or(1));
}

/// `portpilot check <port>` — on-demand health probe.
pub async fn check(port: u16) -> Result<()> {
    let c = Client::new();
    let resp = c.call(Request::ProbePort { port }).await?;
    if !resp.ok { anyhow::bail!(resp.error.unwrap_or_default()); }
    let h: Health = serde_json::from_value(resp.payload.unwrap())?;
    println!("{}", serde_json::to_string_pretty(&h)?);
    Ok(())
}

/// Await child, handling Ctrl-C gracefully.
/// First Ctrl-C → child already got SIGINT (same pgroup), give 5s to exit.
/// Timeout → SIGKILL.
async fn wait_for_child(child: &mut tokio::process::Child) -> Result<std::process::ExitStatus> {
    tokio::select! {
        res = child.wait() => Ok(res?),
        _ = tokio::signal::ctrl_c() => {
            eprintln!("\n[portpilot] interrupted — waiting for child…");
            match tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
                Ok(Ok(s)) => Ok(s),
                Ok(Err(e)) => Err(e.into()),
                Err(_) => {
                    eprintln!("[portpilot] child didn't exit in 5s — sending SIGKILL");
                    let _ = child.kill().await;
                    Ok(child.wait().await?)
                }
            }
        }
    }
}

fn fmt_health(h: Option<&Health>) -> String {
    let Some(h) = h else { return "—".into() };
    match h.status {
        HealthStatus::Healthy => match h.http_status {
            Some(code) => format!("✓ {code}"),
            None => format!("✓ {}ms", h.latency_ms.unwrap_or(0)),
        },
        HealthStatus::Degraded => format!("⚠ {}", h.http_status.unwrap_or(0)),
        HealthStatus::Unhealthy => "✗".into(),
        HealthStatus::Unknown => "?".into(),
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() > n { format!("{}…", &s[..n-1]) } else { s.to_string() }
}
