mod rpc;
mod server;
mod watcher;
mod web;
mod health;

use anyhow::Result;
use portpilot_core::health::ProbeConfig;
use portpilot_core::Registry;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex, RwLock};
use watcher::SharedState;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let data_dir = dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("portpilot");
    std::fs::create_dir_all(&data_dir)?;
    let registry = Arc::new(Registry::open(&data_dir.join("registry.db"))?);

    let (tx, _rx) = broadcast::channel(256);
    let state = Arc::new(SharedState {
        ports: RwLock::new(Vec::new()),
        events: tx,
        registry,
        assign_lock: Mutex::new(()),
        health: RwLock::new(HashMap::new()),
        probe_config: ProbeConfig::default(),
    });

    let sock = data_dir.join("portpilot.sock").to_string_lossy().to_string();

    tokio::spawn(watcher::watch_loop(state.clone(), 1500));

    // Health loop — configurable via env, defaults to 10s
    let health_interval_secs: u64 = std::env::var("PORTPILOT_HEALTH_INTERVAL_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10);
    {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            health::health_loop(st, std::time::Duration::from_secs(health_interval_secs)).await;
        });
    }

    // Web UI server (new) — configurable via env, defaults to 7431
    let web_port: u16 = std::env::var("PORTPILOT_WEB_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(7431);
    {
        let st = state.clone();
        tokio::spawn(async move {
            if let Err(e) = web::run(web_port, st).await {
                tracing::error!("web server failed: {e}");
            }
        });
    }

    server::run(&sock, state).await
}
