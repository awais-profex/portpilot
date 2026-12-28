use crate::client::{Client, rpc::{KillSignal, Request}};
use portpilot_core::health::{Health, HealthStatus};
use portpilot_core::model::{Event, ExpectedPortsResult, Lease, LeaseInfo, PortEntry, Project, ProjectRef};
use portpilot_core::import::import_from_project;
use portpilot_core::docker::DockerInfo;
use portpilot_core::tunnel::TunnelInfo;
use portpilot_core::events::LoggedEvent;
use portpilot_core::env_file::{resolve_preferred_port, write_env_port};
use portpilot_core::project::project_for_path;
use anyhow::{anyhow, Result};
use tokio::process::Command;
use std::collections::{HashMap, HashSet};
use crate::git_hooks;
use crate::ide;
use std::time::{Duration, Instant};
use portpilot_core::project::stable_id;

#[cfg(unix)]
fn set_process_group(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    unsafe {
        cmd.as_std_mut().pre_exec(|| {
            if libc::setpgid(0, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}
#[cfg(not(unix))]
fn set_process_group(_cmd: &mut Command) {}
#[cfg(unix)]
fn signal_process_group(pid: u32, signal: i32) -> std::io::Result<()> {
    if unsafe { libc::kill(-(pid as i32), signal) } == 0 { Ok(()) }
    else { Err(std::io::Error::last_os_error()) }
}

pub async fn list(port_filter: Option<u16>) -> Result<()> {
    let c = Client::new();
    let resp = c.call(Request::ListPorts).await?;
    if !resp.ok { anyhow::bail!(resp.error.unwrap_or_default()); }
    let ports: Vec<portpilot_core::model::PortEntry> =
        serde_json::from_value(resp.payload.unwrap())?;

    println!(
        "{:<6} {:<14} {:<8} {:<15} {:<18} {:<10} {}",
        "PORT", "PROCESS", "PID", "BIND", "PROJECT", "HEALTH", "SRC"
    );
    for p in ports {
        if port_filter.map_or(true, |f| f == p.port) {
            println!(
                "{:<6} {:<14} {:<8} {:<15} {:<18} {:<10} {}",
                p.port,
                truncate(&p.process_name, 14),
                p.pid.map(|x| x.to_string()).unwrap_or("-".into()),
                p.bind_addr,
                truncate(p.project.as_ref().map(|x| x.name.as_str()).unwrap_or("-"), 18),
                fmt_health(p.health.as_ref()),
                if p.docker.is_some() { "docker" } else if p.systemd.is_some() { "systemd" } else { "-" },
            );
        }
    }
    Ok(())
}

pub async fn systemd_list() -> Result<()> {
    let client = Client::new();
    let response = client.call(Request::ListPorts).await?;
    if !response.ok { anyhow::bail!(response.error.unwrap_or_default()); }
    let ports: Vec<PortEntry> = serde_json::from_value(response.payload.unwrap())?;
    let systemd_ports: Vec<&PortEntry> = ports.iter().filter(|port| port.systemd.is_some()).collect();
    if systemd_ports.is_empty() { println!("no systemd-managed ports"); return Ok(()); }
    println!("{:<6} {:<28} {:<12} {:<10} {}", "PORT", "UNIT", "STATE", "HEALTH", "DESCRIPTION");
    for port in systemd_ports {
        let info = port.systemd.as_ref().expect("filtered systemd port");
        println!("{:<6} {:<28} {:<12} {:<10} {}",
            port.port, truncate(&info.unit, 28), truncate(&info.active_state, 12),
            fmt_health(port.health.as_ref()), truncate(info.description.as_deref().unwrap_or("-"), 40));
    }
    Ok(())
}

pub async fn systemd_restart(unit: String) -> Result<()> {
    let client = Client::new();
    let unit_name = if unit.ends_with(".service") { unit } else { format!("{unit}.service") };
    let response = client.call(Request::RestartSystemdUnit { unit: unit_name.clone() }).await?;
    if response.ok { eprintln!("[portpilot] restarted {unit_name}"); Ok(()) }
    else { anyhow::bail!("{}", response.error.unwrap_or_default()) }
}

pub async fn docker() -> Result<()> {
    let client = Client::new();
    let response = client.call(Request::ListPorts).await?;
    if !response.ok { anyhow::bail!(response.error.unwrap_or_default()); }
    let ports: Vec<PortEntry> = serde_json::from_value(response.payload.unwrap())?;
    let docker_ports: Vec<&PortEntry> = ports.iter().filter(|port| port.docker.is_some()).collect();
    if docker_ports.is_empty() {
        println!("no docker containers with published ports");
        return Ok(());
    }
    println!("{:<6} {:<24} {:<20} {:<10} {:<18} {}", "PORT", "CONTAINER", "IMAGE", "SERVICE", "PROJECT", "HEALTH");
    for port in docker_ports {
        let info = port.docker.as_ref().expect("filtered Docker entry");
        println!("{:<6} {:<24} {:<20} {:<10} {:<18} {}",
            port.port,
            truncate(&info.container_name, 24),
            truncate(&info.image, 20),
            truncate(info.compose_service.as_deref().unwrap_or("-"), 10),
            truncate(info.compose_project.as_deref().unwrap_or("-"), 18),
            fmt_health(port.health.as_ref()));
    }
    Ok(())
}


/// Stop a Docker container by name or published host port.
pub async fn docker_stop(arg: String, force: bool) -> Result<()> {
    let client = Client::new();
    let container_name = resolve_container(&client, &arg).await?;
    let response = client.call(Request::StopDockerContainer {
        name: container_name.clone(),
        force,
    }).await?;
    if response.ok {
        let message = response.payload
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("stopped container '{container_name}'"));
        eprintln!("[portpilot] {message}");
        Ok(())
    } else {
        anyhow::bail!("{}", response.error.unwrap_or_default())
    }
}

async fn resolve_container(client: &Client, arg: &str) -> Result<String> {
    if let Ok(port) = arg.parse::<u16>() {
        if let Ok(response) = client.call(Request::ListPorts).await {
            if response.ok {
                if let Some(payload) = response.payload {
                    if let Ok(ports) = serde_json::from_value::<Vec<PortEntry>>(payload) {
                        if let Some(info) = ports.iter()
                            .find(|entry| entry.port == port)
                            .and_then(|entry| entry.docker.as_ref())
                        {
                            return Ok(info.container_name.clone());
                        }
                    }
                }
            }
        }
    }
    Ok(arg.to_owned())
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
fn resolve_preferred(project: &ProjectRef, cli_override: Option<u16>) -> Option<(u16, &'static str)> {
    if let Some(port) = cli_override {
        if port > 0 {
            return Some((port, "--port flag"));
        }
    }
    resolve_preferred_port(std::path::Path::new(&project.root))
}

/// `portpilot run -- <command>` — assign a port and run a foreground command.
pub async fn run(cmd: Vec<String>, port_override: Option<u16>, write_env: bool) -> Result<()> {
    if cmd.is_empty() {
        anyhow::bail!("usage: portpilot run [--port N] [--write-env] -- <command>");
    }

    let cwd = std::env::current_dir()?;
    let project = project_for_path(&cwd)
        .ok_or_else(|| anyhow!("no project marker above {}", cwd.display()))?;
    let preferred = resolve_preferred(&project, port_override);
    if let Some((port, source)) = &preferred {
        eprintln!("[portpilot] preferred port {} (from {})", port, source);
    }

    let client = Client::new();
    let resp = client.call(Request::AssignPort {
        project: project.clone(),
        preferred: preferred.as_ref().map(|(port, _)| *port),
        command: Some(cmd.join(" ")),
    }).await?;
    if !resp.ok {
        anyhow::bail!("assign failed: {}", resp.error.unwrap_or_default());
    }
    let lease: LeaseInfo = serde_json::from_value(resp.payload.unwrap())?;
    if let Some(warning) = &lease.warning {
        eprintln!("[portpilot] ⚠ {warning}");
    }

    if write_env {
        let env_path = std::path::Path::new(&project.root).join(".env");
        write_env_port(&env_path, lease.port)?;
        eprintln!("[portpilot] wrote PORT={} to {}", lease.port, env_path.display());
    }

    eprintln!("[portpilot] project={} port={} lease={}", project.name, lease.port, lease.lease_id);
    eprintln!("[portpilot] running: {}", cmd.join(" "));
    let mut builder = Command::new(&cmd[0]);
    builder
        .args(&cmd[1..])
        .current_dir(&cwd)
        .env("PORT", lease.port.to_string())
        .env("PORTPILOT_PORT", lease.port.to_string())
        .env("PORTPILOT_PROJECT", &project.name)
        .env("PORTPILOT_LEASE", &lease.lease_id);
    set_process_group(&mut builder);
    let mut child = builder.spawn()?;
    let pid = child.id().ok_or_else(|| anyhow!("spawned process has no pid"))?;
    let status = wait_for_child(pid, &mut child).await?;
    let _ = client.call(Request::ReleaseLease { lease_id: lease.lease_id }).await;
    eprintln!("[portpilot] child exited with {:?}", status.code());
    std::process::exit(status.code().unwrap_or(1));
}

/// Start a managed service and assign its PORT environment variable.
pub async fn up(
    cmd: Vec<String>,
    detach: bool,
    port_override: Option<u16>,
    write_env: bool,
) -> Result<()> {
    if cmd.is_empty() {
        anyhow::bail!("usage: portpilot up [-d] [--port N] [--write-env] -- <command>");
    }
    // Route Docker Compose through managed pre-flight and lease registration.
    if is_docker_compose(&cmd) {
        return up_docker_compose(cmd, detach, port_override, write_env).await;
    }
    let cwd = std::env::current_dir()?;
    let project = project_for_path(&cwd)
        .ok_or_else(|| anyhow!("no project marker above {}", cwd.display()))?;
    let preferred = resolve_preferred(&project, port_override);
    if let Some((port, source)) = &preferred {
        eprintln!("[portpilot] preferred port {} (from {})", port, source);
    }

    let client = Client::new();
    let command_str = cmd.join(" ");
    let resp = client.call(Request::AssignPort {
        project: project.clone(),
        preferred: preferred.as_ref().map(|(port, _)| *port),
        command: Some(command_str),
    }).await?;
    if !resp.ok {
        anyhow::bail!("assign failed: {}", resp.error.unwrap_or_default());
    }
    let lease: LeaseInfo = serde_json::from_value(resp.payload.unwrap())?;
    if let Some(warning) = &lease.warning {
        eprintln!("[portpilot] ⚠ {warning}");
    }

    if write_env {
        let env_path = std::path::Path::new(&project.root).join(".env");
        write_env_port(&env_path, lease.port)?;
        eprintln!("[portpilot] wrote PORT={} to {}", lease.port, env_path.display());
    }

    eprintln!("[portpilot] project={} port={} lease={}", project.name, lease.port, lease.lease_id);
    let mut builder = Command::new(&cmd[0]);
    builder.current_dir(&cwd)
        .args(&cmd[1..])
        .env("PORT", lease.port.to_string())
        .env("PORTPILOT_PORT", lease.port.to_string())
        .env("PORTPILOT_PROJECT", &project.name)
        .env("PORTPILOT_LEASE", &lease.lease_id);

    if detach {
        let log_dir = std::env::temp_dir().join("portpilot-logs");
        std::fs::create_dir_all(&log_dir)?;
        let log_file = log_dir.join(format!("{}-{}.log", project.name, lease.port));
        let out = std::fs::File::create(&log_file)?;
        let err = out.try_clone()?;
        builder.stdout(out).stderr(err).stdin(std::process::Stdio::null());
        set_process_group(&mut builder);

        let mut child = match builder.spawn() {
            Ok(child) => child,
            Err(error) => {
                let _ = client.call(Request::ReleaseLease { lease_id: lease.lease_id }).await;
                return Err(error.into());
            }
        };
        let pid = child.id().ok_or_else(|| anyhow!("spawned process has no pid"))?;
        let recorded = client.call(Request::RecordLeasePid {
            lease_id: lease.lease_id.clone(),
            pid,
        }).await;
        if !matches!(recorded, Ok(ref response) if response.ok) {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let _ = client.call(Request::ReleaseLease { lease_id: lease.lease_id }).await;
            anyhow::bail!("daemon did not record child pid; child was stopped");
        }
        drop(child);
        eprintln!("[portpilot] detached pid={} port={} log={}", pid, lease.port, log_file.display());
        Ok(())
    } else {
        set_process_group(&mut builder);
        let mut child = match builder.spawn() {
            Ok(child) => child,
            Err(error) => {
                let _ = client.call(Request::ReleaseLease { lease_id: lease.lease_id }).await;
                return Err(error.into());
            }
        };
        if let Some(pid) = child.id() {
            let recorded = client.call(Request::RecordLeasePid {
                lease_id: lease.lease_id.clone(),
                pid,
            }).await;
            if !matches!(recorded, Ok(ref response) if response.ok) {
                let _ = child.start_kill();
                let _ = child.wait().await;
                let _ = client.call(Request::ReleaseLease { lease_id: lease.lease_id }).await;
                anyhow::bail!("daemon did not record child pid; child was stopped");
            }
        }
        let pid = child.id().ok_or_else(|| anyhow!("spawned process has no pid"))?;
        let status = wait_for_child(pid, &mut child).await?;
        let _ = client.call(Request::ReleaseLease { lease_id: lease.lease_id }).await;
        std::process::exit(status.code().unwrap_or(1));
    }
}



fn is_docker_compose(cmd: &[String]) -> bool {
    if cmd.len() >= 3 && cmd[0] == "docker" && cmd[1] == "compose" {
        return cmd[2..].iter().any(|argument| argument == "up");
    }
    cmd.first().map(String::as_str) == Some("docker-compose")
        && cmd[1..].iter().any(|argument| argument == "up")
}

#[derive(Default, Debug)]
struct ComposeArgs {
    config_files: Vec<String>,
    project_name: Option<String>,
    project_dir: Option<String>,
    env_files: Vec<String>,
    detach: bool,
}

fn parse_compose_args(args: &[String]) -> ComposeArgs {
    let mut parsed = ComposeArgs::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-f" | "--file" => {
                i += 1;
                if let Some(value) = args.get(i) { parsed.config_files.push(value.clone()); }
            }
            "-p" | "--project-name" => {
                i += 1;
                if let Some(value) = args.get(i) { parsed.project_name = Some(value.clone()); }
            }
            "--project-directory" => {
                i += 1;
                if let Some(value) = args.get(i) { parsed.project_dir = Some(value.clone()); }
            }
            "--env-file" => {
                i += 1;
                if let Some(value) = args.get(i) { parsed.env_files.push(value.clone()); }
            }
            "-d" | "--detach" => parsed.detach = true,
            _ => {}
        }
        i += 1;
    }
    parsed
}

fn build_config_args(parsed: &ComposeArgs) -> Vec<String> {
    let mut args = Vec::new();
    for file in &parsed.config_files {
        args.push("-f".to_owned());
        args.push(file.clone());
    }
    if let Some(name) = &parsed.project_name {
        args.extend(["-p".to_owned(), name.clone()]);
    }
    if let Some(dir) = &parsed.project_dir {
        args.extend(["--project-directory".to_owned(), dir.clone()]);
    }
    for file in &parsed.env_files {
        args.extend(["--env-file".to_owned(), file.clone()]);
    }
    args.extend(["config".to_owned(), "--format".to_owned(), "json".to_owned()]);
    args
}

fn extract_published_ports(config: &serde_json::Value) -> Vec<(u16, u16, String, String)> {
    let mut output = Vec::new();
    let Some(services) = config.get("services").and_then(serde_json::Value::as_object) else {
        return output;
    };
    for (service_name, service) in services {
        let Some(ports) = service.get("ports").and_then(serde_json::Value::as_array) else {
            continue;
        };
        for entry in ports {
            let (published, target, protocol) = match entry {
                serde_json::Value::Object(object) => {
                    let published = object.get("published").and_then(|value| {
                        value.as_str().map(str::to_owned)
                            .or_else(|| value.as_u64().map(|number| number.to_string()))
                    }).and_then(|value| value.parse::<u16>().ok());
                    let target = object.get("target").and_then(serde_json::Value::as_u64)
                        .and_then(|number| u16::try_from(number).ok());
                    let protocol = object.get("protocol").and_then(serde_json::Value::as_str)
                        .unwrap_or("tcp").to_owned();
                    (published, target, protocol)
                }
                serde_json::Value::String(spec) => {
                    let (spec, protocol) = spec.split_once('/').unwrap_or((spec, "tcp"));
                    let parts: Vec<&str> = spec.split(':').collect();
                    if parts.len() == 2 {
                        (parts[0].parse::<u16>().ok(), parts[1].parse::<u16>().ok(), protocol.to_owned())
                    } else {
                        (None, None, protocol.to_owned())
                    }
                }
                _ => (None, None, "tcp".to_owned()),
            };
            if let (Some(host_port), Some(container_port)) = (published, target) {
                if host_port > 0 && container_port > 0 {
                    output.push((host_port, container_port, protocol, service_name.clone()));
                }
            }
        }
    }
    output
}

async fn run_docker_compose_config(
    config_args: &[String],
    working_dir: &std::path::Path,
) -> Result<serde_json::Value> {
    let output = tokio::process::Command::new("docker")
        .arg("compose")
        .args(config_args)
        .current_dir(working_dir)
        .output()
        .await?;
    if !output.status.success() {
        anyhow::bail!("docker compose config failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(serde_json::from_slice(&output.stdout)
        .map_err(|error| anyhow!("docker compose config returned invalid JSON: {error}"))?)
}

async fn up_docker_compose(
    cmd: Vec<String>,
    detach: bool,
    _port_override: Option<u16>,
    _write_env: bool,
) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let compose_args = if cmd[0] == "docker" { &cmd[2..] } else { &cmd[1..] };
    let parsed = parse_compose_args(compose_args);
    let requested_dir = match &parsed.project_dir {
        Some(path) => {
            let path = std::path::PathBuf::from(path);
            if path.is_absolute() { path } else { cwd.join(path) }
        }
        None => cwd.clone(),
    };
    let working_dir = std::fs::canonicalize(&requested_dir).unwrap_or(requested_dir);
    let config = run_docker_compose_config(&build_config_args(&parsed), &cwd).await?;
    let project_name = parsed.project_name.clone()
        .or_else(|| config.get("name").and_then(serde_json::Value::as_str).map(str::to_owned))
        .or_else(|| working_dir.file_name().map(|name| name.to_string_lossy().to_string()))
        .unwrap_or_else(|| "compose".to_owned());
    let project = ProjectRef {
        id: format!("docker:{}", stable_id(&format!("{}:{}", working_dir.to_string_lossy(), project_name))),
        name: project_name.clone(),
        root: working_dir.to_string_lossy().to_string(),
    };
    let expected = extract_published_ports(&config);
    let expected_ports: HashSet<u16> = expected.iter().map(|(host, _, _, _)| *host).collect();

    if expected_ports.is_empty() {
        eprintln!("[portpilot] no published ports in compose file — starting without leases");
    } else {
        let mut display_ports: Vec<u16> = expected_ports.iter().copied().collect();
        display_ports.sort_unstable();
        eprintln!("[portpilot] compose will claim {} port(s): {:?}", expected_ports.len(), display_ports);
    }

    let client = Client::new();
    let ports_response = client.call(Request::ListPorts).await?;
    if !ports_response.ok { anyhow::bail!("port pre-flight lookup failed: {}", ports_response.error.unwrap_or_default()); }
    let current_ports: Vec<PortEntry> = serde_json::from_value(ports_response.payload.unwrap_or_default())?;
    let leases_response = client.call(Request::ListLeases).await?;
    if !leases_response.ok { anyhow::bail!("lease pre-flight lookup failed: {}", leases_response.error.unwrap_or_default()); }
    let leases: Vec<Lease> = serde_json::from_value(leases_response.payload.unwrap_or_default())?;

    let bound: HashSet<u16> = current_ports.iter().map(|entry| entry.port).collect();
    let projects_response = client.call(Request::ListProjects).await?;
    if !projects_response.ok { anyhow::bail!("project lookup failed: {}", projects_response.error.unwrap_or_default()); }
    let projects: Vec<Project> = serde_json::from_value(projects_response.payload.unwrap_or_default())?;
    let lease_project_id = projects.iter()
        .find(|registered| registered.root == project.root)
        .map(|registered| registered.id.clone())
        .unwrap_or_else(|| project.id.clone());
    let managed_docker_leases: HashSet<u16> = leases.iter()
        .filter(|lease| lease.project_id == lease_project_id && lease.docker_container.is_some())
        .map(|lease| lease.port)
        .collect();
    let mut conflicts = Vec::<(u16, String)>::new();
    for port in &expected_ports {
        if managed_docker_leases.contains(port) { continue; }
        if bound.contains(port) {
            let owner = current_ports.iter().find(|entry| entry.port == *port)
                .map(|entry| entry.docker.as_ref()
                    .map(|docker| format!("container '{}'", docker.container_name))
                    .unwrap_or_else(|| format!("process '{}'", entry.process_name)))
                .unwrap_or_else(|| "unknown".to_owned());
            conflicts.push((*port, owner));
        }
    }
    if !conflicts.is_empty() {
        eprintln!("[portpilot] ✗ port conflict detected — compose was not started:");
        for (port, owner) in &conflicts {
            eprintln!("    port {port} is already in use by {owner}");
        }
        anyhow::bail!("resolve port conflicts before starting compose");
    }

    eprintln!("[portpilot] running: {}", cmd.join(" "));
    let mut builder = tokio::process::Command::new(&cmd[0]);
    builder.args(&cmd[1..]).current_dir(&cwd);
    set_process_group(&mut builder);
    let want_detach = detach || parsed.detach;

    if !want_detach {
        let mut child = builder.spawn()?;
        let pid = child.id().ok_or_else(|| anyhow!("compose process has no pid"))?;
        let status = wait_for_child(pid, &mut child).await?;
        if !status.success() { anyhow::bail!("docker compose exited with {:?}", status.code()); }
        return Ok(());
    }

    let mut child = builder.spawn()?;
    let status = child.wait().await?;
    if !status.success() {
        anyhow::bail!("docker compose up -d exited with {:?}", status.code());
    }
    if expected_ports.is_empty() {
        eprintln!("[portpilot] compose started (no published ports to lease)");
        return Ok(());
    }

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let response = client.call(Request::ListPorts).await?;
        if !response.ok { anyhow::bail!("Docker port scan failed: {}", response.error.unwrap_or_default()); }
        let current: Vec<PortEntry> = serde_json::from_value(response.payload.unwrap_or_default())?;
        let matched: Vec<&PortEntry> = current.iter().filter(|entry| {
            entry.docker.as_ref().and_then(|docker| docker.compose_project.as_deref())
                == Some(project_name.as_str())
                && expected_ports.contains(&entry.port)
        }).collect();
        let matched_ports: HashSet<u16> = matched.iter().map(|entry| entry.port).collect();

        if expected_ports.is_subset(&matched_ports) {
            let command = format!("docker compose -p {} up -d", project_name);
            let mut registered = 0usize;
            for entry in &matched {
                if let Some(docker) = &entry.docker {
                    match client.call(Request::RegisterDockerLease {
                        project: project.clone(),
                        port: entry.port,
                        container_name: docker.container_name.clone(),
                        command: Some(command.clone()),
                    }).await {
                        Ok(response) if response.ok => registered += 1,
                        Ok(response) => eprintln!("    ! lease port {}: {}", entry.port, response.error.unwrap_or_default()),
                        Err(error) => eprintln!("    ! lease port {}: {error}", entry.port),
                    }
                }
            }
            let mut shown: Vec<u16> = matched_ports.into_iter().collect();
            shown.sort_unstable();
            eprintln!(
                "[portpilot] started {} published port(s) on {:?} — {} lease(s) registered",
                shown.len(), shown, registered
            );
            if registered != shown.len() {
                anyhow::bail!("compose is running, but one or more Docker port leases could not be registered");
            }
            return Ok(());
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "compose started but expected ports {:?} were not all discovered within 30s (discovered: {:?})",
                expected_ports, matched_ports
            );
        }
    }
}


fn has_compose_file(dir: &str) -> bool {
    const FILES: &[&str] = &["docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml"];
    let path = std::path::Path::new(dir);
    FILES.iter().any(|file| path.join(file).is_file())
}

async fn find_docker_project_by_wd(client: &Client, working_dir: &str) -> Option<(String, String)> {
    let response = client.call(Request::ListPorts).await.ok()?;
    if !response.ok { return None; }
    let ports: Vec<PortEntry> = serde_json::from_value(response.payload?).ok()?;
    ports.into_iter().find_map(|port| {
        let docker = port.docker?;
        if docker.working_dir.as_deref() == Some(working_dir) {
            Some((docker.compose_project?, docker.working_dir?))
        } else { None }
    })
}

/// Stop native leases and any matching Docker Compose project.

pub async fn down(project_arg: Option<String>, force: bool) -> Result<()> {
    let client = Client::new();
    let registry_project = resolve_project(&client, project_arg.clone()).await.ok();
    let cwd = std::env::current_dir()?;
    let cwd_string = cwd.to_string_lossy().to_string();
    let cwd_project = project_for_path(&cwd);
    let docker_from_cwd = find_docker_project_by_wd(&client, &cwd_string).await;

    let name = if let Some(explicit) = project_arg.clone() {
        explicit
    } else if let Some((docker_name, _)) = &docker_from_cwd {
        docker_name.clone()
    } else if let Some(project) = &registry_project {
        project.name.clone()
    } else if let Some(project) = &cwd_project {
        project.name.clone()
    } else {
        anyhow::bail!("cannot determine project name — pass it explicitly or run from a project directory");
    };

    eprintln!("[portpilot] stopping project '{}'", name);
    let mut did_something = false;
    let mut failed = false;

    // 1. Stop native leases belonging to the resolved registry project.
    if let Some(project) = &registry_project {
        let leases_before: Vec<Lease> = client.call(Request::ListLeases).await.ok().filter(|r| r.ok).and_then(|r| serde_json::from_value(r.payload.unwrap_or_default()).ok()).unwrap_or_default();
        let project_ports: HashSet<u16> = leases_before.iter().filter(|l| l.project_id == project.id).map(|l| l.port).collect();
        let tunnels_before: Vec<TunnelInfo> = client.call(Request::ListTunnels).await.ok().filter(|r| r.ok).and_then(|r| serde_json::from_value(r.payload.unwrap_or_default()).ok()).unwrap_or_default();
        match client.call(Request::ListLeases).await {
            Ok(response) if response.ok => {
                let leases: Vec<Lease> = serde_json::from_value(response.payload.unwrap_or_default())?;
                for lease in leases.into_iter().filter(|lease| lease.project_id == project.id && lease.docker_container.is_none()) {
                    did_something = true;
                    if lease.pid.is_none() {
                        let bound = match client.call(Request::ListPorts).await {
                            Ok(response) if response.ok => {
                                let current: Vec<PortEntry> = serde_json::from_value(response.payload.unwrap_or_default())?;
                                current.iter().any(|entry| entry.port == lease.port)
                            }
                            Ok(response) => { failed = true; eprintln!("    ! port lookup: {}", response.error.unwrap_or_default()); continue; }
                            Err(error) => { failed = true; eprintln!("    ! port lookup: {error}"); continue; }
                        };
                        if !bound {
                            eprintln!("  releasing unbound claimed lease port {}", lease.port);
                            match client.call(Request::ReleaseLease { lease_id: lease.id }).await {
                                Ok(result) if result.ok => eprintln!("    ✓ released"),
                                Ok(result) => { failed = true; eprintln!("    ! {}", result.error.unwrap_or_default()); }
                                Err(error) => { failed = true; eprintln!("    ! rpc error: {error}"); }
                            }
                            continue;
                        }
                        eprintln!("  stopping claimed lease port {}", lease.port);
                        match client.call(Request::Kill {
                            port: lease.port,
                            signal: if force { KillSignal::Kill } else { KillSignal::Term },
                        }).await {
                            Ok(result) if result.ok => {
                                eprintln!("    ✓ {}", result.payload.unwrap_or_default());
                                match client.call(Request::ReleaseLease { lease_id: lease.id }).await {
                                    Ok(released) if released.ok => {}
                                    Ok(released) => { failed = true; eprintln!("    ! lease release: {}", released.error.unwrap_or_default()); }
                                    Err(error) => { failed = true; eprintln!("    ! lease release rpc error: {error}"); }
                                }
                            }
                            Ok(result) => { failed = true; eprintln!("    ! {}", result.error.unwrap_or_default()); }
                            Err(error) => { failed = true; eprintln!("    ! rpc error: {error}"); }
                        }
                        continue;
                    }
                    eprintln!("  stopping lease port {} (pid {:?})", lease.port, lease.pid);
                    match client.call(Request::StopLease {
                        lease_id: lease.id, force, wait_ms: 3000,
                    }).await {
                        Ok(result) if result.ok => eprintln!("    ✓ {}", result.payload.unwrap_or_default()),
                        Ok(result) => { failed = true; eprintln!("    ! {}", result.error.unwrap_or_default()); }
                        Err(error) => { failed = true; eprintln!("    ! rpc error: {error}"); }
                    }
                }
            }
            Ok(response) => { failed = true; eprintln!("  ! lease lookup: {}", response.error.unwrap_or_default()); }
            Err(error) => { failed = true; eprintln!("  ! lease lookup: {error}"); }
        }
        for tunnel in tunnels_before.into_iter().filter(|t| project_ports.contains(&t.port)) {
            eprintln!("  stopping tunnel on port {} ({})", tunnel.port, tunnel.public_url);
            let _ = client.call(Request::StopTunnel { port: tunnel.port }).await;
        }
    }

    // 2. Stop the entire Compose project when its label matches.
    let mut compose_matched = false;
    match client.call(Request::ListPorts).await {
        Ok(response) if response.ok => {
            let ports: Vec<PortEntry> = serde_json::from_value(response.payload.unwrap_or_default())?;
            let matches: Vec<&PortEntry> = ports.iter().filter(|entry| {
                entry.docker.as_ref()
                    .and_then(|docker| docker.compose_project.as_deref()) == Some(name.as_str())
            }).collect();
            if !matches.is_empty() {
                compose_matched = true;
                did_something = true;
                let working_dir = matches.iter()
                    .find_map(|entry| entry.docker.as_ref()?.working_dir.clone())
                    .or_else(|| registry_project.as_ref().map(|project| project.root.clone()))
                    .unwrap_or_default();
                eprintln!("  stopping docker compose '{}' ({} published port(s))", name, matches.len());
                match client.call(Request::StopDockerCompose {
                    project_name: name.clone(), working_dir, force,
                }).await {
                    Ok(result) if result.ok => eprintln!("    ✓ {}", result.payload.unwrap_or_default()),
                    Ok(result) => { failed = true; eprintln!("    ! {}", result.error.unwrap_or_default()); }
                    Err(error) => { failed = true; eprintln!("    ! rpc error: {error}"); }
                }
            }
        }
        Ok(response) => { failed = true; eprintln!("  ! port lookup: {}", response.error.unwrap_or_default()); }
        Err(error) => { failed = true; eprintln!("  ! port lookup: {error}"); }
    }

    // 3. Compose fallback when the daemon restarted before Docker discovery.
    if !compose_matched {
        let root = registry_project.as_ref().map(|project| project.root.as_str())
            .or_else(|| cwd_project.as_ref().map(|project| project.root.as_str()));
        if let Some(root) = root {
            if has_compose_file(root) {
                did_something = true;
                eprintln!("  trying docker compose down in {root} (scanner may not have refreshed yet)");
                match client.call(Request::StopDockerCompose {
                    project_name: name.clone(), working_dir: root.to_owned(), force,
                }).await {
                    Ok(result) if result.ok => eprintln!("    ✓ {}", result.payload.unwrap_or_default()),
                    Ok(result) => { failed = true; eprintln!("    ! {}", result.error.unwrap_or_default()); }
                    Err(error) => { failed = true; eprintln!("    ! rpc error: {error}"); }
                }
            }
        }
    }

    // 4. Exact-name standalone match only. Compose containers are deliberately excluded.
    match client.call(Request::ListPorts).await {
        Ok(response) if response.ok => {
            let ports: Vec<PortEntry> = serde_json::from_value(response.payload.unwrap_or_default())?;
            let mut seen = std::collections::HashSet::<String>::new();
            let standalone: Vec<DockerInfo> = ports.iter()
                .filter_map(|entry| entry.docker.as_ref())
                .filter(|docker| {
                    docker.container_name == name
                        && docker.compose_project.is_none()
                        && seen.insert(docker.container_id.clone())
                })
                .cloned()
                .collect();

            for docker in standalone {
                did_something = true;
                eprintln!("  stopping standalone container '{}'", docker.container_name);
                match client.call(Request::StopDockerContainer {
                    name: docker.container_name.clone(), force,
                }).await {
                    Ok(result) if result.ok => eprintln!("    ✓ {}", result.payload.unwrap_or_default()),
                    Ok(result) => { failed = true; eprintln!("    ! {}", result.error.unwrap_or_default()); }
                    Err(error) => { failed = true; eprintln!("    ! rpc error: {error}"); }
                }
            }
        }
        Ok(response) => { failed = true; eprintln!("  ! Docker lookup: {}", response.error.unwrap_or_default()); }
        Err(error) => { failed = true; eprintln!("  ! Docker lookup: {error}"); }
    }

    if !did_something {
        eprintln!("[portpilot] nothing to stop for '{}'", name);
    } else if !failed {
        eprintln!("[portpilot] done");
    }
    if failed {
        anyhow::bail!("one or more services could not be stopped");
    }
    Ok(())
}

async fn resolve_project(client: &Client, arg: Option<String>) -> Result<Project> {
    let response = client.call(Request::ListProjects).await?;
    if !response.ok { anyhow::bail!(response.error.unwrap_or_default()); }
    let projects: Vec<Project> = serde_json::from_value(response.payload.unwrap_or_default())?;

    if let Some(name) = arg {
        if let Some(project) = projects.iter().find(|project| project.name == name) {
            return Ok(project.clone());
        }
        let ports_response = client.call(Request::ListPorts).await?;
        if ports_response.ok {
            let ports: Vec<PortEntry> = serde_json::from_value(ports_response.payload.unwrap_or_default())?;
            for port in ports {
                if let Some(info) = port.docker {
                    if info.compose_project.as_deref() == Some(name.as_str()) {
                        return Ok(Project {
                            id: port.project.map(|project| project.id).unwrap_or_else(|| format!("docker:{name}")),
                            name: name.clone(),
                            root: info.working_dir.unwrap_or_default(),
                            expected_ports: vec![],
                            last_command: None,
                            created_at: chrono::Utc::now(),
                        });
                    }
                }
            }
        }
        anyhow::bail!("project '{}' not found", name);
    }

    let cwd = std::env::current_dir()?;
    let local = project_for_path(&cwd).ok_or_else(|| anyhow!(
        "no project marker above {} (or pass project name)", cwd.display()
    ))?;
    if let Some(project) = projects.iter().find(|project| project.id == local.id || project.root == local.root) {
        return Ok(project.clone());
    }
    if let Some((docker_name, working_dir)) = find_docker_project_by_wd(client, &local.root).await {
        return Ok(Project {
            id: format!("docker:{}", portpilot_core::project::stable_id(&format!("{}:{}", working_dir, docker_name))),
            name: docker_name,
            root: working_dir,
            expected_ports: vec![],
            last_command: None,
            created_at: chrono::Utc::now(),
        });
    }
    anyhow::bail!("project '{}' not registered yet — run portpilot up once", local.name)
}

/// Show how the current project's preferred port is resolved.
pub async fn env_show() -> Result<()> {
    let cwd = std::env::current_dir()?;
    let project = project_for_path(&cwd)
        .ok_or_else(|| anyhow!("no project marker above {}", cwd.display()))?;
    println!("project:        {}", project.name);
    println!("root:           {}", project.root);

    let root = std::path::Path::new(&project.root);
    match resolve_preferred_port(root) {
        Some((port, source)) => println!("preferred port: {port} (from {source})"),
        None => println!("preferred port: (none) — will use range 41000–41099"),
    }
    if root.join(".env.local").exists() {
        println!(".env.local:     present");
    }
    if root.join(".env").exists() {
        println!(".env:           present");
    }
    Ok(())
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


#[cfg(unix)]
async fn wait_for_child(pid: u32, child: &mut tokio::process::Child) -> Result<std::process::ExitStatus> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut sigint = signal(SignalKind::interrupt())?;
    let mut sigterm = signal(SignalKind::terminate())?;
    loop {
        tokio::select! {
            result = child.wait() => return Ok(result?),
            _ = sigint.recv() => {
                eprintln!("\n[portpilot] SIGINT — forwarding to process group {pid}");
                let _ = signal_process_group(pid, libc::SIGINT);
                match tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
                    Ok(Ok(status)) => return Ok(status),
                    Ok(Err(error)) => return Err(error.into()),
                    Err(_) => {
                        eprintln!("[portpilot] process group still running — sending SIGKILL");
                        let _ = signal_process_group(pid, libc::SIGKILL);
                        let _ = child.kill().await;
                        return Ok(child.wait().await?);
                    }
                }
            }
            _ = sigterm.recv() => {
                eprintln!("\n[portpilot] SIGTERM — forwarding to process group {pid}");
                let _ = signal_process_group(pid, libc::SIGTERM);
            }
        }
    }
}
#[cfg(not(unix))]
async fn wait_for_child(_pid: u32, child: &mut tokio::process::Child) -> Result<std::process::ExitStatus> {
    tokio::select! {
        result = child.wait() => Ok(result?),
        _ = tokio::signal::ctrl_c() => {
            match tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
                Ok(Ok(status)) => Ok(status),
                Ok(Err(error)) => Err(error.into()),
                Err(_) => { let _ = child.kill().await; Ok(child.wait().await?) }
            }
        }
    }
}
/// Restart recorded services. Shell-quoted argument fidelity is deferred.
pub async fn restart(project_arg: Option<String>) -> Result<()> {
    let client = Client::new();
    let project = resolve_project(&client, project_arg).await?;
    let response = client.call(Request::ListLeases).await?;
    if !response.ok { anyhow::bail!(response.error.unwrap_or_default()); }
    let leases: Vec<Lease> = serde_json::from_value(response.payload.unwrap())?;
    let mine: Vec<Lease> = leases.into_iter().filter(|l| l.project_id == project.id).collect();
    if mine.is_empty() { anyhow::bail!("no active leases for '{}' — start it with portpilot up first", project.name); }
    let commands: Vec<(u16, String)> = mine.iter().filter_map(|lease| {
        lease.command.clone().filter(|command| !command.trim().is_empty()).map(|command| (lease.port, command))
    }).collect();
    if commands.is_empty() { anyhow::bail!("no recorded commands for '{}' — cannot restart", project.name); }
    for lease in &mine {
        let stopped = client.call(Request::StopLease { lease_id: lease.id.clone(), force: false, wait_ms: 3000 }).await?;
        if !stopped.ok { anyhow::bail!("could not stop port {}: {}", lease.port, stopped.error.unwrap_or_default()); }
    }
    let original_dir = std::env::current_dir()?;
    std::env::set_current_dir(&project.root)?;
    let restarted = async {
        for (port, command) in commands {
            let args: Vec<String> = command.split_whitespace().map(str::to_owned).collect();
            if !args.is_empty() { up(args, true, Some(port), false).await?; }
        }
        Ok::<(), anyhow::Error>(())
    }.await;
    let restored = std::env::set_current_dir(original_dir);
    restarted?;
    restored?;
    eprintln!("[portpilot] restarted '{}'", project.name);
    Ok(())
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


pub async fn events(limit: usize, event_type: Option<String>) -> Result<()> {
    let client = Client::new();
    let response = client.call(Request::ListEvents { limit: limit.min(1000) }).await?;
    if !response.ok { anyhow::bail!(response.error.unwrap_or_default()); }
    let events: Vec<LoggedEvent> = serde_json::from_value(response.payload.unwrap())?;
    let filtered: Vec<_> = events.into_iter().filter(|entry| {
        event_type.as_deref().map_or(true, |filter| event_type_name(&entry.event) == filter)
    }).collect();
    if filtered.is_empty() { println!("(no events)"); return Ok(()); }
    for entry in filtered {
        println!("{}  {}", entry.ts.format("%Y-%m-%d %H:%M:%S"), summarize_event(&entry.event));
    }
    Ok(())
}

pub async fn orphans() -> Result<()> {
    let client = Client::new();
    let response = client.call(Request::ListPorts).await?;
    if !response.ok { anyhow::bail!(response.error.unwrap_or_default()); }
    let ports: Vec<PortEntry> = serde_json::from_value(response.payload.unwrap())?;
    let orphans: Vec<&PortEntry> = ports.iter().filter(|port| port.orphan).collect();
    if orphans.is_empty() { println!("no orphan ports"); return Ok(()); }
    println!("{:<6} {:<15} {:<8} {:<15} {}", "PORT", "PROCESS", "PID", "BIND", "PROJECT");
    for port in orphans {
        println!("{:<6} {:<15} {:<8} {:<15} {}",
            port.port, truncate(&port.process_name, 15),
            port.pid.map(|pid| pid.to_string()).unwrap_or("-".into()),
            port.bind_addr,
            port.project.as_ref().map(|project| project.name.as_str()).unwrap_or("(unknown)"));
    }
    Ok(())
}

fn event_type_name(event: &Event) -> &'static str {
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
    }
}

fn summarize_event(event: &Event) -> String {
    match event {
        Event::PortOpened(port) => format!("OPEN    port={} proc={} pid={:?} project={}",
            port.port, port.process_name, port.pid,
            port.project.as_ref().map(|project| project.name.as_str()).unwrap_or("-")),
        Event::PortClosed { port, pid } => format!("CLOSE   port={} pid={:?}", port, pid),
        Event::ProjectRegistered(project) => format!("PROJECT {}", project.name),
        Event::LeaseAssigned(lease) => format!("LEASE+  port={} lease={}", lease.port, lease.lease_id),
        Event::LeaseReleased { lease_id, port } => format!("LEASE-  port={} lease={}", port, lease_id),
        Event::HealthUpdated { port, health } => format!("HEALTH  port={} status={:?}", port, health.status),
        Event::OrphanDetected { port, pid, process_name, project } => format!(
            "ORPHAN  port={} proc={} pid={:?} project={}", port, process_name, pid,
            project.as_ref().map(|project| project.name.as_str()).unwrap_or("(unknown)")),
        Event::ScanTick { at, count } => format!("TICK    at={} count={}", at.to_rfc3339(), count),
        Event::DockerDetected { port, info } => format!("DOCKER+  port={} container={} image={} project={}",
            port, info.container_name, info.image, info.compose_project.as_deref().unwrap_or("-")),
        Event::DockerRemoved { port, container_id } => format!("DOCKER-  port={} container={}", port, container_id),
        Event::SystemdDetected { port, info } => format!("SYSTEMD+ port={} unit={}", port, info.unit),
        Event::SystemdRemoved { port, unit } => format!("SYSTEMD- port={} unit={}", port, unit),
    }
}


/// Install PortPilot's advisory post-checkout hook in the current repository.
pub async fn git_install(force: bool) -> Result<()> {
    let git_dir = git_hooks::git_dir_from_cwd()
        .map_err(|_| anyhow!("not in a git repository"))?;
    let hooks_dir = git_dir.join("hooks");
    git_hooks::install_hook(
        &hooks_dir,
        "post-checkout",
        git_hooks::POST_CHECKOUT_HOOK,
        force,
    )?;

    let hook_path = hooks_dir.join("post-checkout");
    eprintln!("[portpilot] installed hook: {}", hook_path.display());
    eprintln!("[portpilot] runs `portpilot git check --quiet` on branch checkout");
    eprintln!("[portpilot] daemon must be running for warnings to appear");
    Ok(())
}

pub async fn git_uninstall() -> Result<()> {
    let git_dir = git_hooks::git_dir_from_cwd()
        .map_err(|_| anyhow!("not in a git repository"))?;
    let hooks_dir = git_dir.join("hooks");
    match git_hooks::uninstall_hook(&hooks_dir, "post-checkout")? {
        true => eprintln!("[portpilot] removed post-checkout hook"),
        false => eprintln!("[portpilot] no post-checkout hook found"),
    }
    Ok(())
}

pub async fn git_status() -> Result<()> {
    let git_dir = match git_hooks::git_dir_from_cwd() {
        Ok(dir) => dir,
        Err(_) => {
            eprintln!("not in a git repository");
            return Ok(());
        }
    };
    let hooks_dir = git_dir.join("hooks");
    println!("Git dir:        {}", git_dir.display());
    println!("Hooks dir:      {}", hooks_dir.display());

    let hook_path = hooks_dir.join("post-checkout");
    if !hook_path.exists() && std::fs::symlink_metadata(&hook_path).is_err() {
        println!("post-checkout:  not installed");
        println!();
        println!("Install with:   portpilot git install");
    } else if git_hooks::is_installed(&hooks_dir, "post-checkout") {
        println!("post-checkout:  installed by portpilot ✓");
    } else {
        println!("post-checkout:  exists but not ours");
        println!("                → portpilot git install --force  to replace");
    }
    Ok(())
}

/// The public check wrapper is deliberately non-failing so Git checkout is never blocked.
pub async fn git_check(quiet: bool) -> Result<()> {
    if let Err(error) = git_check_inner(quiet).await {
        if !quiet {
            eprintln!("[portpilot] check error: {error}");
        }
    }
    Ok(())
}

async fn git_check_inner(quiet: bool) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let project = project_for_path(&cwd)
        .ok_or_else(|| anyhow!("no project marker above {}", cwd.display()))?;
    let mut wanted: HashMap<u16, String> = HashMap::new();

    if let Some((port, source)) = resolve_preferred_port(std::path::Path::new(&project.root)) {
        wanted.insert(port, source.to_string());
    }

    let client = Client::new();
    let projects: Vec<Project> = match client.call(Request::ListProjects).await {
        Ok(response) if response.ok => serde_json::from_value(response.payload.unwrap_or_default())?,
        Ok(response) => {
            if !quiet { eprintln!("[portpilot] daemon unavailable — skipping port check: {}", response.error.unwrap_or_default()); }
            return Ok(());
        }
        Err(error) => {
            if !quiet { eprintln!("[portpilot] daemon not running — skipping port check ({error})"); }
            return Ok(());
        }
    };

    if let Some(registry_project) = projects.iter().find(|item| {
        item.id == project.id || item.root == project.root
    }) {
        for port in &registry_project.expected_ports {
            wanted.entry(*port).or_insert_with(|| "registry expected_ports".to_string());
        }
    }

    if wanted.is_empty() {
        if !quiet {
            eprintln!("[portpilot] no expected ports for '{}'", project.name);
        }
        return Ok(());
    }

    let ports: Vec<PortEntry> = match client.call(Request::ListPorts).await {
        Ok(response) if response.ok => serde_json::from_value(response.payload.unwrap_or_default())?,
        Ok(response) => {
            if !quiet { eprintln!("[portpilot] could not list ports — skipping check: {}", response.error.unwrap_or_default()); }
            return Ok(());
        }
        Err(error) => {
            if !quiet { eprintln!("[portpilot] could not list ports — skipping check: {error}"); }
            return Ok(());
        }
    };

    // If leases cannot be read, skip rather than falsely flagging this project's own service.
    let leases: Vec<Lease> = match client.call(Request::ListLeases).await {
        Ok(response) if response.ok => serde_json::from_value(response.payload.unwrap_or_default())?,
        Ok(response) => {
            if !quiet { eprintln!("[portpilot] could not list leases — skipping check: {}", response.error.unwrap_or_default()); }
            return Ok(());
        }
        Err(error) => {
            if !quiet { eprintln!("[portpilot] could not list leases — skipping check: {error}"); }
            return Ok(());
        }
    };

    let mut wanted_sorted: Vec<(u16, String)> = wanted.into_iter().collect();
    wanted_sorted.sort_by_key(|(port, _)| *port);
    let mut conflicts = 0u32;

    for (port, source) in &wanted_sorted {
        let leased_by_us = leases.iter().any(|lease| {
            lease.port == *port && lease.project_id == project.id
        });

        match ports.iter().find(|entry| entry.port == *port) {
            Some(_) if leased_by_us => {
                if !quiet {
                    eprintln!("[portpilot] ✓ port {} ({}) — leased by '{}'", port, source, project.name);
                }
            }
            Some(entry) => {
                let owner = entry.docker.as_ref()
                    .map(|docker| format!("docker container '{}'", docker.container_name))
                    .or_else(|| entry.systemd.as_ref().map(|systemd| format!("systemd unit '{}'", systemd.unit)))
                    .unwrap_or_else(|| format!("process '{}' (pid {:?})", entry.process_name, entry.pid));
                eprintln!("[portpilot] ⚠ port {} ({}) is in use by {}", port, source, owner);
                conflicts += 1;
            }
            None => {
                if !quiet {
                    eprintln!("[portpilot] ✓ port {} ({}) is free", port, source);
                }
            }
        }
    }

    if conflicts > 0 {
        eprintln!("[portpilot] {} conflict(s) — your dev server may fail to start", conflicts);
    }
    Ok(())
}



/// Import expected ports from the current project's recognized config files.
pub async fn import(dry_run: bool, reset: bool, json_out: bool) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let project = project_for_path(&cwd)
        .ok_or_else(|| anyhow!("no project marker above {}", cwd.display()))?;
    let imported = import_from_project(std::path::Path::new(&project.root));

    // JSON output is intentionally read-only, even when --dry-run is omitted.
    if json_out {
        println!("{}", serde_json::to_string_pretty(&imported)?);
        return Ok(());
    }

    if imported.is_empty() {
        println!("[portpilot] no ports found in config files under {}", project.root);
        println!();
        println!("Recognized sources:");
        println!("  - docker-compose.yml / compose.yml (fixed published ports)");
        println!("  - package.json (scripts: --port N / PORT=N / -p N)");
        println!("  - Cargo.toml ([package.metadata.portpilot])");
        println!("  - pyproject.toml ([tool.portpilot])");
        println!("  - .env / .env.local (PORT=)");
        if !dry_run {
            // An empty reset is meaningful: clear stale imported expectations.
            if reset {
                let response = Client::new().call(Request::SetExpectedPorts {
                    project: project.clone(), ports: Vec::new(), reset: true,
                }).await?;
                if !response.ok { anyhow::bail!("{}", response.error.unwrap_or_default()); }
                let result: ExpectedPortsResult = serde_json::from_value(response.payload.unwrap_or_default())?;
                println!();
                println!("[portpilot] expected_ports for '{}' cleared: {:?}", project.name, result.after);
            }
        }
        return Ok(());
    }

    let mut grouped: std::collections::BTreeMap<u16, Vec<(String, String)>> =
        std::collections::BTreeMap::new();
    for entry in &imported {
        grouped.entry(entry.port).or_default()
            .push((entry.source.as_str().to_owned(), entry.detail.clone()));
    }

    println!("[portpilot] found {} unique port(s) for '{}':", grouped.len(), project.name);
    for (port, sources) in &grouped {
        println!("  {}", port);
        for (source, detail) in sources {
            println!("    ← {} ({})", source, detail);
        }
    }

    if dry_run {
        println!();
        println!("[portpilot] dry-run — not saved to registry");
        return Ok(());
    }

    let ports: Vec<u16> = grouped.keys().copied().collect();
    let response = Client::new().call(Request::SetExpectedPorts {
        project: project.clone(), ports, reset,
    }).await?;
    if !response.ok { anyhow::bail!("{}", response.error.unwrap_or_default()); }
    let result: ExpectedPortsResult = serde_json::from_value(
        response.payload.ok_or_else(|| anyhow!("import response had no payload"))?
    )?;

    println!();
    println!("[portpilot] expected_ports for '{}' updated{}", project.name, if reset { " (reset)" } else { "" });
    if result.added.is_empty() && result.removed.is_empty() {
        println!("  no changes (already up to date)");
    } else {
        if !result.added.is_empty() { println!("  + {:?}", result.added); }
        if !result.removed.is_empty() { println!("  - {:?}", result.removed); }
    }
    println!("  = {:?}", result.after);
    Ok(())
}

pub async fn claim(write_env: bool, explicit_port: Option<u16>) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let project = project_for_path(&cwd)
        .ok_or_else(|| anyhow!("no project marker above {}", cwd.display()))?;
    let client = Client::new();

    let leases_response = client.call(Request::ListLeases).await?;
    if !leases_response.ok {
        anyhow::bail!("lease lookup failed: {}", leases_response.error.unwrap_or_default());
    }
    let leases: Vec<Lease> = serde_json::from_value(leases_response.payload.unwrap_or_default())?;
    if let Some(existing) = leases.iter().find(|lease| lease.project_id == project.id && lease.docker_container.is_none()) {
        if write_env {
            write_env_port(&std::path::Path::new(&project.root).join(".env"), existing.port)?;
        }
        println!("{}", existing.port);
        return Ok(());
    }

    let preferred = explicit_port.or_else(|| {
        resolve_preferred_port(std::path::Path::new(&project.root)).map(|(port, _)| port)
    });
    let response = client.call(Request::AssignPort {
        project: project.clone(),
        preferred,
        command: Some("IDE debug port claim".to_owned()),
    }).await?;
    if !response.ok { anyhow::bail!("assign failed: {}", response.error.unwrap_or_default()); }
    let lease: LeaseInfo = serde_json::from_value(
        response.payload.ok_or_else(|| anyhow!("assign response had no payload"))?
    )?;
    if let Some(warning) = &lease.warning { eprintln!("[portpilot] ⚠ {warning}"); }
    if write_env {
        write_env_port(&std::path::Path::new(&project.root).join(".env"), lease.port)?;
    }
    println!("{}", lease.port);
    Ok(())
}

pub async fn project_port(project_arg: Option<String>, exit_code: bool) -> Result<()> {
    let client = Client::new();
    let cwd = std::env::current_dir()?;
    let (project_id, project_root, project_name) = if let Some(name) = project_arg {
        let response = client.call(Request::ListProjects).await?;
        if !response.ok { anyhow::bail!("{}", response.error.unwrap_or_default()); }
        let projects: Vec<Project> = serde_json::from_value(response.payload.unwrap_or_default())?;
        let found = projects.into_iter().find(|project| project.name == name)
            .ok_or_else(|| anyhow!("project '{}' not found", name))?;
        (found.id, found.root, found.name)
    } else {
        let local = project_for_path(&cwd)
            .ok_or_else(|| anyhow!("no project marker above {}", cwd.display()))?;
        (local.id, local.root, local.name)
    };

    if let Ok(response) = client.call(Request::ListLeases).await {
        if response.ok {
            if let Ok(leases) = serde_json::from_value::<Vec<Lease>>(response.payload.unwrap_or_default()) {
                if let Some(lease) = leases.iter().find(|lease| lease.project_id == project_id) {
                    println!("{}", lease.port);
                    return Ok(());
                }
            }
        }
    }
    if let Some((port, _source)) = resolve_preferred_port(std::path::Path::new(&project_root)) {
        println!("{port}");
        return Ok(());
    }
    if exit_code { anyhow::bail!("no port assigned or configured for '{}'", project_name); }
    Ok(())
}

pub async fn ide_vscode_init(dev_cmd: Option<String>, _force: bool) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let path = ide::tasks_json_path(&cwd);
    std::fs::create_dir_all(path.parent().expect("tasks.json parent"))?;
    let existing = if path.exists() {
        let content = std::fs::read_to_string(&path)?;
        Some(serde_json::from_str(&content)
            .map_err(|error| anyhow!("tasks.json is not valid JSON: {error}"))?)
    } else { None };
    let tasks = ide::vscode_tasks(dev_cmd.as_deref());
    let count = tasks.len();
    let merged = ide::merge_tasks_json(existing, tasks);
    let serialized = serde_json::to_string_pretty(&merged)?;
    let temp_path = path.with_extension("json.portpilot-tmp");
    std::fs::write(&temp_path, format!("{serialized}\n"))?;
    std::fs::rename(&temp_path, &path)?;

    eprintln!("[portpilot] wrote {}", path.display());
    eprintln!("[portpilot] {count} PortPilot task(s) available in VS Code: Terminal -> Run Task");
    if dev_cmd.is_none() {
        eprintln!();
        eprintln!("[portpilot] edit the start dev server task in .vscode/tasks.json and replace its echo placeholder");
        eprintln!("[portpilot] example: portpilot up -d -- npm run dev");
    }
    eprintln!();
    eprintln!("[portpilot] for F5 debug workflows:");
    eprintln!("  1. Set \"envFile\": \"\${workspaceFolder}/.env\" in .vscode/launch.json");
    eprintln!("  2. Set \"preLaunchTask\": \"portpilot: claim port (for debug)\"");
    eprintln!("  3. Press F5 — PortPilot claims the port and updates .env");
    Ok(())
}

pub async fn ide_vscode_status() -> Result<()> {
    let cwd = std::env::current_dir()?;
    let path = ide::tasks_json_path(&cwd);
    println!("workspace:   {}", cwd.display());
    println!("tasks.json:  {}", path.display());
    if !path.exists() {
        println!("status:      not installed");
        println!();
        println!("Install with:  portpilot ide vscode init");
        return Ok(());
    }
    let content = std::fs::read_to_string(&path)?;
    let root: serde_json::Value = serde_json::from_str(&content)
        .map_err(|error| anyhow!("tasks.json is not valid JSON: {error}"))?;
    let total = root.get("tasks").and_then(|value| value.as_array()).map(Vec::len).unwrap_or(0);
    let ours = ide::count_portpilot_tasks(&root);
    println!("status:      {}", if ours > 0 { "installed ✓" } else { "no portpilot tasks" });
    println!("total tasks: {total}");
    println!("portpilot:   {ours}");
    if let Some(tasks) = root.get("tasks").and_then(|value| value.as_array()) {
        for task in tasks {
            if let Some(label) = task.get("label").and_then(|value| value.as_str()) {
                if label.starts_with("portpilot:") { println!("  - {label}"); }
            }
        }
    }
    Ok(())
}

pub async fn ide_vscode_remove() -> Result<()> {
    let cwd = std::env::current_dir()?;
    let path = ide::tasks_json_path(&cwd);
    if !path.exists() {
        eprintln!("[portpilot] no tasks.json found — nothing to remove");
        return Ok(());
    }
    let content = std::fs::read_to_string(&path)?;
    let mut root: serde_json::Value = serde_json::from_str(&content)
        .map_err(|error| anyhow!("tasks.json is not valid JSON: {error}"))?;
    let removed = ide::remove_portpilot_tasks(&mut root);
    if removed > 0 {
        let serialized = serde_json::to_string_pretty(&root)?;
        let temp_path = path.with_extension("json.portpilot-tmp");
        std::fs::write(&temp_path, format!("{serialized}\n"))?;
        std::fs::rename(&temp_path, &path)?;
    }
    eprintln!("[portpilot] removed {removed} task(s) from {}", path.display());
    Ok(())
}

pub async fn expose(port:u16,provider:Option<String>)->Result<()> { let c=Client::new(); eprintln!("[portpilot] starting tunnel on port {port}…"); let r=c.call(Request::StartTunnel{port,provider}).await?; if !r.ok { anyhow::bail!("{}",r.error.unwrap_or_default()); } let t:TunnelInfo=serde_json::from_value(r.payload.unwrap())?; println!("{}",t.public_url); eprintln!("[portpilot] tunnel active via {} (pid {})",t.provider.as_str(),t.pid); Ok(()) }
pub async fn unexpose(port:u16)->Result<()> { let r=Client::new().call(Request::StopTunnel{port}).await?; if !r.ok { anyhow::bail!("{}",r.error.unwrap_or_default()); } eprintln!("[portpilot] tunnel on port {port} stopped"); Ok(()) }
pub async fn tunnels_list()->Result<()> { let r=Client::new().call(Request::ListTunnels).await?; if !r.ok { anyhow::bail!("{}",r.error.unwrap_or_default()); } let ts:Vec<TunnelInfo>=serde_json::from_value(r.payload.unwrap_or_default())?; if ts.is_empty(){println!("no active tunnels");return Ok(())} println!("{:<6} {:<12} {:<12} {}","PORT","PROVIDER","PID","PUBLIC URL"); for t in ts {println!("{:<6} {:<12} {:<12} {}",t.port,t.provider.as_str(),t.pid,t.public_url);} Ok(()) }
