mod client;
mod commands;
mod tui;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "portpilot", version, about = "Local port manager")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// List ports (table)
    List { #[arg(short, long)] port: Option<u16> },
    /// Show details for a port
    Whois { port: u16 },
    /// Kill process on a port
    Kill { port: u16, #[arg(short, long)] force: bool },
    /// Run a command with an auto-assigned port
    Run {
        /// Command to run (use `--` to separate)
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Start a service with an automatically assigned port
    Up {
        /// Run in background and print pid/port
        #[arg(short, long)]
        detach: bool,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Stop all managed services for a project
    Down {
        /// Project name (defaults to the current directory's project)
        project: Option<String>,
        /// Send SIGKILL instead of SIGTERM
        #[arg(short, long)]
        force: bool,
    },
    /// Probe a port's health on demand
    Check { port: u16 },
    /// Interactive TUI (default)
    Tui,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Some(Cmd::List { port }) => commands::list(port).await,
        Some(Cmd::Whois { port }) => commands::whois(port).await,
        Some(Cmd::Kill { port, force }) => commands::kill(port, force).await,
        Some(Cmd::Run { command }) => commands::run(command).await,
        Some(Cmd::Up { detach, command }) => commands::up(command, detach).await,
        Some(Cmd::Down { project, force }) => commands::down(project, force).await,
        Some(Cmd::Check { port }) => commands::check(port).await,
        Some(Cmd::Tui) | None => tui::run().await,
    }
}
