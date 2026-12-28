use super::PortScanner;
use crate::error::Result;
use crate::model::{PortEntry, Protocol};
use std::collections::HashMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub struct ProcfsScanner;

impl PortScanner for ProcfsScanner {
    fn name(&self) -> &'static str { "procfs" }

    fn scan(&self) -> Result<Vec<PortEntry>> {
        let inodes = parse_proc_net_tcp("/proc/net/tcp")?;
        let inodes6 = parse_proc_net_tcp("/proc/net/tcp6")?;
        let pid_map = map_inodes_to_pids()?;

        let mut entries = Vec::new();
        for (port, addr, inode) in inodes.into_iter().chain(inodes6) {
            let pid = pid_map.get(&inode).copied();
            let (process_name, started_at) = pid
                .and_then(|p| process_info(p).ok())
                .unwrap_or((inode.clone(), None));
            entries.push(PortEntry {
                port,
                pid,
                process_name,
                bind_addr: addr,
                protocol: Protocol::Tcp,
                project: None,          // filled by project mapper
                started_at,
                health: None,           // filled by daemon health loop
                orphan: false,          // enriched by daemon watcher
                docker: None,           // enriched by Docker task
                systemd: None,          // enriched by systemd task
                tunnel: None,
            });
        }
        Ok(entries)
    }
}

/// Parse /proc/net/tcp — returns listening entries only (state 0A).
fn parse_proc_net_tcp(path: &str) -> Result<Vec<(u16, IpAddr, String)>> {
    let content = fs::read_to_string(path)?;
    let mut out = Vec::new();
    for line in content.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 { continue; }
        if cols[3] != "0A" { continue; } // 0A = LISTEN

        let (addr_hex, port_hex) = cols[1].split_once(':').unwrap();
        let port = u16::from_str_radix(port_hex, 16).unwrap_or(0);
        let addr = parse_hex_addr(addr_hex);
        let inode = cols[9].to_string();
        out.push((port, addr, inode));
    }
    Ok(out)
}

fn parse_hex_addr(hex: &str) -> IpAddr {
    // /proc encodes as little-endian u32 (IPv4) or 4x u32 (IPv6)
    if hex.len() == 8 {
        let b = u32::from_str_radix(hex, 16).unwrap_or(0).to_le_bytes();
        IpAddr::V4(Ipv4Addr::new(b[0], b[1], b[2], b[3]))
    } else {
        // IPv6 — simplified: take last 32 bits for display; refine later
        IpAddr::V6(Ipv6Addr::LOCALHOST)
    }
}

/// Build socket-inode → PID map by walking /proc/<pid>/fd.
fn map_inodes_to_pids() -> Result<HashMap<String, u32>> {
    let mut map = HashMap::new();
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let pid = match entry.file_name().to_string_lossy().parse::<u32>() {
            Ok(p) => p,
            Err(_) => continue,
        };
        let fd_dir = entry.path().join("fd");
        let Ok(fds) = fs::read_dir(&fd_dir) else { continue };
        for fd in fds.flatten() {
            if let Ok(target) = fs::read_link(fd.path()) {
                let s = target.to_string_lossy();
                if let Some(inode) = s.strip_prefix("socket:[")
                    .and_then(|s| s.strip_suffix(']'))
                {
                    map.insert(inode.to_string(), pid);
                }
            }
        }
    }
    Ok(map)
}

fn process_info(pid: u32) -> Result<(String, Option<chrono::DateTime<chrono::Utc>>)> {
    let cmdline = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
    Ok((cmdline.trim().to_string(), None))
}
