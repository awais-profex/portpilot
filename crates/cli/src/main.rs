mod client;
mod commands;
mod tui;
mod git_hooks;
mod ide;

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
        /// Explicit preferred port (overrides environment and .env files)
        #[arg(long)]
        port: Option<u16>,
        /// Write the assigned port back to the project's .env file
        #[arg(long)]
        write_env: bool,
        /// Command to run (use `--` to separate)
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Start a service with an automatically assigned port
    Up {
        /// Run in background and print pid/port
        #[arg(short, long)]
        detach: bool,
        /// Explicit preferred port
        #[arg(long)]
        port: Option<u16>,
        /// Write the assigned port back to the project's .env file
        #[arg(long)]
        write_env: bool,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Restart recorded services for a project
    Restart {
        /// Project name (defaults to current directory project)
        project: Option<String>,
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
    /// Inspect preferred-port resolution for the current project
    Env {
        #[command(subcommand)]
        cmd: Option<EnvCmd>,
    },
    /// Show recent daemon events
    Events {
        #[arg(short, long, default_value = "50")]
        limit: usize,
        #[arg(long = "type")]
        event_type: Option<String>,
    },
    /// Show bound ports not managed by PortPilot
    Orphans,
    /// Docker container management
    Docker {
        #[command(subcommand)]
        cmd: Option<DockerCmd>,
    },
    /// Systemd user unit management
    Systemd { #[command(subcommand)] cmd: Option<SystemdCmd> },
    /// Git hook integration
    Git {
        #[command(subcommand)]
        cmd: GitCmd,
    },
    /// Import expected ports from project config files
    Import {
        /// Show what would be imported without saving
        #[arg(long)]
        dry_run: bool,
        /// Replace existing expected_ports instead of merging
        #[arg(long)]
        reset: bool,
        /// Output parsed ports as JSON (implies dry-run)
        #[arg(long)]
        json: bool,
    },
    Claim { #[arg(long)] write_env: bool, #[arg(long)] port: Option<u16> },
    ProjectPort { project: Option<String>, #[arg(long)] exit_code: bool },
    Ide { #[command(subcommand)] cmd: IdeCmd },
    Expose { port:u16, #[arg(short,long)] provider:Option<String> },
    Unexpose { port:u16 },
    Tunnels,
    /// Interactive TUI (default)
    Tui,
}

#[derive(Subcommand)]
enum GitCmd {
    /// Install the post-checkout hook into .git/hooks/
    Install {
        /// Overwrite an existing non-portpilot hook
        #[arg(short, long)]
        force: bool,
    },
    /// Remove the portpilot hook
    Uninstall,
    /// Show hook installation status
    Status,
    /// Check for port conflicts (used by the hook; also runnable manually)
    Check {
        /// Suppress non-conflict output (used by the hook)
        #[arg(short, long)]
        quiet: bool,
    },
}

#[derive(Subcommand)]
enum IdeCmd { Vscode { #[command(subcommand)] cmd: VscodeCmd } }

#[derive(Subcommand)]
enum VscodeCmd {
    Init { #[arg(long)] dev_cmd: Option<String>, #[arg(short, long)] force: bool },
    Status,
    Remove,
}

#[derive(Subcommand)]
enum EnvCmd {
    Show,
}

#[derive(Subcommand)]
enum DockerCmd {
    /// List container-published ports (default)
    List,
    /// Stop a container by name or published port
    Stop {
        /// Container name OR published port number
        target: String,
        /// Use docker kill (SIGKILL) instead of docker stop
        #[arg(short, long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum SystemdCmd {
    /// List systemd-managed ports (default)
    List,
    /// Restart a systemd user unit
    Restart { unit: String },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Some(Cmd::List { port }) => commands::list(port).await,
        Some(Cmd::Whois { port }) => commands::whois(port).await,
        Some(Cmd::Kill { port, force }) => commands::kill(port, force).await,
        Some(Cmd::Run { command, port, write_env }) => commands::run(command, port, write_env).await,
        Some(Cmd::Up { detach, command, port, write_env }) => commands::up(command, detach, port, write_env).await,
        Some(Cmd::Down { project, force }) => commands::down(project, force).await,
        Some(Cmd::Restart { project }) => commands::restart(project).await,
        Some(Cmd::Check { port }) => commands::check(port).await,
        Some(Cmd::Events { limit, event_type }) => commands::events(limit, event_type).await,
        Some(Cmd::Orphans) => commands::orphans().await,
        Some(Cmd::Systemd { cmd }) => match cmd {
            None | Some(SystemdCmd::List) => commands::systemd_list().await,
            Some(SystemdCmd::Restart { unit }) => commands::systemd_restart(unit).await,
        },
        Some(Cmd::Docker { cmd }) => match cmd {
            None | Some(DockerCmd::List) => commands::docker().await,
            Some(DockerCmd::Stop { target, force }) => commands::docker_stop(target, force).await,
        },
        Some(Cmd::Import { dry_run, reset, json }) => commands::import(dry_run, reset, json).await,
        Some(Cmd::Claim { write_env, port }) => commands::claim(write_env, port).await,
        Some(Cmd::ProjectPort { project, exit_code }) => commands::project_port(project, exit_code).await,
        Some(Cmd::Ide { cmd }) => match cmd {
            IdeCmd::Vscode { cmd } => match cmd {
                VscodeCmd::Init { dev_cmd, force } => commands::ide_vscode_init(dev_cmd, force).await,
                VscodeCmd::Status => commands::ide_vscode_status().await,
                VscodeCmd::Remove => commands::ide_vscode_remove().await,
            },
        },
        Some(Cmd::Git { cmd }) => match cmd {
            GitCmd::Install { force } => commands::git_install(force).await,
            GitCmd::Uninstall => commands::git_uninstall().await,
            GitCmd::Status => commands::git_status().await,
            GitCmd::Check { quiet } => commands::git_check(quiet).await,
        },
        Some(Cmd::Env { cmd }) => match cmd.unwrap_or(EnvCmd::Show) {
            EnvCmd::Show => commands::env_show().await,
        },
        Some(Cmd::Expose { port, provider }) => commands::expose(port, provider).await,
        Some(Cmd::Unexpose { port }) => commands::unexpose(port).await,
        Some(Cmd::Tunnels) => commands::tunnels_list().await,
        Some(Cmd::Tui) | None => tui::run().await,
    }
}
