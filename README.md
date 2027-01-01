# PortPilot

[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)
[![Rust](https://img.shields.io/badge/rust-1.75%2B-orange.svg)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/platform-linux-lightgrey.svg)]()
[![PRs Welcome](https://img.shields.io/badge/PRs-welcome-brightgreen.svg)](https://github.com/awais-profex/portpilot/pulls)

> **Never hit `EADDRINUSE` again.** A local daemon + TUI + web UI that knows every listening port on your machine, maps it to a project, manages port assignments so conflicts never happen, and lets you expose or proxy any service with one command.

```
┌────────────────────────────────────────────────────────────────────┐
│  PORT   PROCESS          PID    PROJECT      HEALTH  TUNNEL        │
│  3000   node             8412   my-api       ✓ 200   —             │
│  3001   node             8421   my-web       ✓ 200   🌐 cloudflared│
│  5432   postgres         8100   my-api       ✓ 1ms   —             │
│  8080   nginx            9012   (docker)     ✓ 200   —             │
│  9090   prometheus       9120   (systemd)    ✓ 200   —             │
└────────────────────────────────────────────────────────────────────┘
   One view. Native processes + Docker + systemd. With health,
   leases, tunnels, and proxy config — all driven by one daemon.
```

---

## The problem

You know the drill:

- **"Port 3000 is already in use"** — you switch projects, start `npm run dev`, and it dies. `lsof -i :3000` tells you a PID. You kill it. You restart. You switch back. Repeat.
- **Docker mystery** — `docker compose up` fails because some container from three weeks ago still holds port 8080. `docker ps` shows it. Or maybe it's not even a container — it's a stray `python3 -m http.server` you forgot about.
- **Systemd ambiguity** — a service is bound to port 9090 but you can't remember which unit owns it.
- **No single source of truth** — `lsof`, `docker ps`, `systemctl`, `/proc/net/tcp`, `netstat` all have partial answers. Nothing correlates them.
- **Proxy hell** — every new project needs manual nginx/Caddy config, manual tunnel setup, manual health checks.
- **F5 debugging** — your debugger needs a `PORT` env var, your `.env` has a different one, and `--port 4000` on the CLI overrides both.

Existing tools solve fragments: `lsof` for native, `Traefik` for Docker, `ngrok` for tunnels, `mkcert` + `dnsmasq` for local HTTPS. **PortPilot unifies them behind one daemon, one registry, one view.**

---

## What it does

| You get | Because |
|---|---|
| **Unified port view** | One TUI + web UI + CLI showing native processes, Docker containers, systemd units, and leases — with project mapping and health status |
| **Auto port assignment** | Each project gets a lease from a range (`41000–41099`). `portpilot up -- npm run dev` never conflicts with another project |
| **Conflict pre-detection** | `portpilot up -- docker compose up` fails *before* spawning if any port is taken. Tells you who owns it |
| **Process-tree kill** | Killing a lease kills the whole process tree (`npm` → `nodemon` → `node`). No orphan grandchildren |
| **Health checks** | TCP + HTTP probes per port, every 10s. Instant probe on lease activation. Healthy / degraded / unhealthy badges in TUI + web |
| **Reverse-proxy export** | `portpilot proxy export --format caddy` → drop into config. Works for native, Docker, and systemd services alike |
| **Tunnels** | `portpilot expose 3000` → public URL from `cloudflared` (no auth) or `ngrok`. Cleanup automatic on `down` |
| **Auto-lease Docker** | `docker compose up -d` directly — no wrappers. Ports auto-leased within ~7s. Proxy/health work uniformly |
| **Systemd awareness** | Detects systemd user services via `--user list-units`. One-command `systemctl --user restart` |
| **Event log** | Every port open/close, lease, health transition, tunnel, orphan — persisted to JSONL. `portpilot events` for history |
| **Orphan detection** | Bound ports with no lease and no known project → flagged. Transition-based (no spam) |
| **Git hooks** | `git checkout` warns about port conflicts before you hit "run" |
| **VS Code integration** | 8 ready-made tasks. F5 debug flow with `claim --write-env` + `envFile` |
| **Notifications** | Webhook (Slack, Discord, custom) + desktop notifications on health change, orphans, lease events. Hot-reloaded config |
| **Prometheus** | `/metrics` endpoint. Scrapeable by Prometheus/Grafana |

---

## Install

### Requirements
- **Linux** (procfs-based; macOS and Windows support planned)
- **Rust 1.75+** (edition 2021)
- Optional: `docker` for Docker awareness, `systemctl` for systemd awareness, `cloudflared` or `ngrok` for tunnels

### Build from source

```bash
git clone https://github.com/awais-profex/portpilot
cd portpilot
cargo build --release

# Install binaries
sudo cp target/release/portpilot target/release/portpilot-daemon /usr/local/bin/
```

### Run the daemon

```bash
# In one terminal (or wire up as a systemd --user service — see below)
portpilot-daemon
```

The daemon listens on:
- **Unix socket** `~/.local/share/portpilot/portpilot.sock` (CLI + TUI)
- **Web UI** `http://127.0.0.1:7431` (override with `PORTPILOT_WEB_PORT=8080`)
- **Metrics** `http://127.0.0.1:7431/metrics`

### systemd user service (recommended)

```bash
cat > ~/.config/systemd/user/portpilot.service <<'EOF'
[Unit]
Description=PortPilot daemon

[Service]
ExecStart=%h/.cargo/bin/portpilot-daemon
Restart=on-failure

[Install]
WantedBy=default.target
EOF

systemctl --user daemon-reload
systemctl --user enable --now portpilot.service
```

---

## Quick start

```bash
# 1. See every port on your machine
portpilot list

# 2. Start a project with an auto-assigned port
cd ~/projects/my-api
portpilot up -d -- npm run dev
# [portpilot] project=my-api port=41000 lease=8e3c...

# 3. See it in the TUI
portpilot

# 4. Open the web UI
open http://127.0.0.1:7431

# 5. Expose it publicly
portpilot expose 41000
# https://random-words-1234.trycloudflare.com

# 6. Generate a Caddy config
portpilot proxy export --format caddy > Caddyfile

# 7. Stop it
portpilot down my-api
```

---

## Usage reference

### Core commands

```bash
portpilot                          # TUI (interactive)
portpilot list                     # Table of every bound port
portpilot list --port 3000         # Filter by port
portpilot whois 3000               # Detailed view for one port
portpilot kill 3000                # SIGTERM the process on port 3000
portpilot kill 3000 --force        # SIGKILL
portpilot check 3000               # Probe health on demand
```

### Lifecycle

```bash
portpilot up -d -- npm run dev     # Start in background, lease a port
portpilot up -- npm run dev        # Foreground (Ctrl-C → graceful shutdown)
portpilot down my-api              # Stop all leases + compose projects for my-api
portpilot down --force             # SIGKILL instead of SIGTERM
portpilot restart my-api           # Stop + re-run stored commands
```

Environment variables injected into your process:
- `PORT` — the assigned port
- `PORTPILOT_PORT` — same value
- `PORTPILOT_PROJECT` — project name
- `PORTPILOT_LEASE` — lease ID

### Prefer ports from `.env`

```bash
# .env
PORT=3000

portpilot up -d -- npm run dev
# [portpilot] preferred port 3000 (from .env)
# [portpilot] project=my-api port=3000 lease=...
```

Priority chain: `--port` flag > `PORTPILOT_PORT` env > `.env.local` > `.env` > auto-assign range.

```bash
portpilot up -d --port 3005 -- npm run dev   # explicit override
portpilot up -d --write-env -- npm run dev   # write assigned port back to .env
portpilot env show                            # show resolution + sources
```

### Docker Compose

```bash
portpilot up -d -- docker compose up -d
# [portpilot] compose will claim 2 port(s): [8010, 8011]
# [portpilot] started 2 container(s) — 2 lease(s) created

# Or start directly — watcher auto-leases within 7s:
docker compose up -d

portpilot docker                   # List container-published ports
portpilot docker stop <name|port>  # Stop a container
portpilot down my-project          # Compose + native leases for my-project
```

### Tunnels

```bash
portpilot expose 3000                      # cloudflared by default
portpilot expose 3000 --provider ngrok     # or ngrok
portpilot unexpose 3000
portpilot tunnels                          # List active tunnels
```

### Reverse proxy

```bash
portpilot proxy export --format caddy    # Caddyfile
portpilot proxy export --format nginx    # nginx server blocks
portpilot proxy export --format traefik  # Traefik dynamic config
portpilot proxy export --format caddy --suffix .test --include-unhealthy
portpilot proxy export --format caddy --output /etc/caddy/Caddyfile.d/portpilot.conf
```

### Systemd

```bash
portpilot systemd                     # List systemd-managed ports
portpilot systemd restart myapp.service
```

### Events + orphans + config

```bash
portpilot events                        # Recent event log (default 50)
portpilot events --limit 200 --type OrphanDetected
portpilot orphans                       # Bound ports with no lease/project
portpilot import                        # Import expected_ports from config files
portpilot import --dry-run --json
portpilot import --reset                # Replace existing (instead of merge)
```

### Git hooks

```bash
cd ~/my-project
portpilot git install      # Adds post-checkout hook
portpilot git status       # Installed?
portpilot git uninstall    # Remove
portpilot git check        # Manually check (used by hook)
```

On every branch checkout, warns if your `.env`'s `PORT` is in use by something other than this project.

### VS Code

```bash
portpilot ide vscode init --dev-cmd "npm run dev"
# → .vscode/tasks.json with 8 tasks:
#   - portpilot: start dev server
#   - portpilot: down
#   - portpilot: restart
#   - portpilot: list
#   - portpilot: current port
#   - portpilot: claim port (for debug)
#   - portpilot: orphans
#   - portpilot: events

portpilot ide vscode status
portpilot ide vscode remove
```

**F5 debug flow** — add to `.vscode/launch.json`:

```json
{
  "version": "0.2.0",
  "configurations": [{
    "name": "Node: debug",
    "type": "node",
    "request": "launch",
    "program": "${workspaceFolder}/index.js",
    "envFile": "${workspaceFolder}/.env",
    "preLaunchTask": "portpilot: claim port (for debug)"
  }]
}
```

Press F5 → port claimed, `.env` written, debugger attaches. Shift+F5 → port released.

### Notifications

```bash
portpilot notify init              # Create config template
portpilot notify config            # Show current config
portpilot notify test              # Fire through all targets
portpilot notify test --desktop
portpilot notify test --webhook 0
```

Config at `~/.config/portpilot/notifications.toml`:

```toml
[desktop]
enabled = true
events = ["HealthUpdated", "OrphanDetected"]

[[webhook]]
url = "https://hooks.slack.com/services/T000/B000/XXX"
events = ["HealthUpdated", "OrphanDetected"]
timeout_secs = 5

[cooldown]
default_secs = 60
health_secs = 300
```

Config is reloaded on every event — **no daemon restart needed**.

### Prometheus metrics

```bash
curl http://127.0.0.1:7431/metrics
curl http://127.0.0.1:7431/api/metrics | jq
```

Exposes `portpilot_ports_total`, `portpilot_health_total`, `portpilot_leases_total`, `portpilot_events_total`, `portpilot_orphans_total`, `portpilot_tunnels_total`, etc.

Scrape config:

```yaml
scrape_configs:
  - job_name: portpilot
    static_configs:
      - targets: ['127.0.0.1:7431']
```

---

## Web UI

Open `http://127.0.0.1:7431`:

- **Live port table** with health, tunnel, orphan, Docker, and systemd badges
- **SSE updates** — port open/close, health changes, lease events push instantly
- **Kill button** per port
- **Expose tunnel** button per port (right-click tunnel link to stop)
- **Proxy export modal** — pick format, suffix, include-unhealthy, download
- **Events modal** — filterable history from the JSONL log
- **Filter box** — search port, process, project

---

## Architecture

```
┌──────────────────────────────────────────────────────────────────┐
│                          portpilot-daemon                        │
│                                                                  │
│  ┌────────────┐  ┌────────────┐  ┌────────────┐  ┌──────────┐   │
│  │  Watcher   │  │   Health   │  │   Docker   │  │ Systemd  │   │
│  │  (1.5s)    │  │   (10s)    │  │   (5s)     │  │  (5s)    │   │
│  └─────┬──────┘  └─────┬──────┘  └─────┬──────┘  └────┬─────┘   │
│        │               │               │              │          │
│        └───────────────┴───────┬───────┴──────────────┘          │
│                                │                                 │
│                          SharedState                             │
│          ┌─────────────────────┼─────────────────────┐          │
│          │                     │                     │          │
│  ┌───────▼─────┐  ┌───────▼───────┐  ┌───────▼──────┐          │
│  │  Registry   │  │  Event bus    │  │  Health map  │          │
│  │  (SQLite)   │  │  (broadcast)  │  │  Tunnel map  │          │
│  └─────────────┘  └───────┬───────┘  └──────────────┘          │
│                            │                                    │
│           ┌────────────────┼────────────────┐                   │
│           ▼                ▼                ▼                   │
│    ┌────────────┐   ┌────────────┐   ┌────────────┐            │
│    │ Event log  │   │  Notifier  │   │  Counters  │            │
│    │ (JSONL)    │   │ (webhook/  │   │ (metrics)  │            │
│    │            │   │  desktop)  │   │            │            │
│    └────────────┘   └────────────┘   └────────────┘            │
│                                                                  │
│  ┌──────────────────┐  ┌──────────────────┐  ┌──────────────┐   │
│  │ Unix JSON-RPC    │  │ HTTP + SSE       │  │   /metrics   │   │
│  │ (CLI, TUI)       │  │ (Web UI)         │  │  (Prometheus)│   │
│  └──────────────────┘  └──────────────────┘  └──────────────┘   │
└──────────────────────────────────────────────────────────────────┘
          ▲                    ▲
          │                    │
   ┌──────┴──────┐      ┌──────┴──────┐
   │     CLI     │      │   Web UI    │
   │   + TUI     │      │  (browser)  │
   └─────────────┘      └─────────────┘
```

**Key design decisions:**
- **One daemon, many clients.** CLI, TUI, and web UI all talk to the same daemon. No state duplication.
- **Lease model, not discovery model.** Ports are *reserved* with TTL, not just observed. This is what makes conflict prevention possible.
- **Broadcast event bus.** Health, notify, event-log, counters, and SSE all subscribe independently. Adding a new consumer is one `subscribe()` call.
- **Process-group isolation.** Children spawned by `up` get their own process group (`setpgid`), so `down` tree-kills cleanly.
- **Unix-only for now.** `procfs`, `setpgid`, `kill(-pid)`, `PR_SET_PDEATHSIG` are Linux primitives.

---

## Configuration

### Environment variables

| Variable | Default | Purpose |
|---|---|---|
| `PORTPILOT_WEB_PORT` | `7431` | Web UI + metrics port |
| `PORTPILOT_RANGE_START` | `41000` | Auto-assign range start |
| `PORTPILOT_RANGE_END` | `41099` | Auto-assign range end |
| `PORTPILOT_HEALTH_INTERVAL_SECS` | `10` | Health probe frequency |
| `PORTPILOT_DOCKER_INTERVAL_SECS` | `5` | Docker scan frequency |
| `PORTPILOT_NOTIFY_CONFIG` | `~/.config/portpilot/notifications.toml` | Notification config path |
| `PORTPILOT_PORT` | — | Override preferred port for current shell |
| `RUST_LOG` | `info` | Log verbosity (`debug`, `trace` for troubleshooting) |

### Files

| Path | Purpose |
|---|---|
| `~/.local/share/portpilot/registry.db` | SQLite — projects, leases, expected_ports |
| `~/.local/share/portpilot/events.jsonl` | Event log (JSONL) |
| `~/.local/share/portpilot/portpilot.sock` | Unix socket for CLI/TUI |
| `~/.config/portpilot/notifications.toml` | Notification config |
| `/tmp/portpilot-logs/` | Detached process logs (`{project}-{port}.log`) |

---

## Comparison

| | PortPilot | `lsof`/`ss` | Docker Desktop | Traefik | ngrok | `portfinder` |
|---|---|---|---|---|---|---|
| Native + Docker + systemd unified | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ |
| Auto port assignment (leases) | ✅ | ❌ | ❌ | ❌ | ❌ | ⚠️ (no daemon) |
| Process-tree kill | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ |
| Health checks per port | ✅ | ❌ | ⚠️ (containers only) | ⚠️ (configured backends) | ❌ | ❌ |
| Reverse-proxy export | ✅ | ❌ | ❌ | ✅ (docker) | ❌ | ❌ |
| One-command tunnel | ✅ | ❌ | ❌ | ❌ | ✅ | ❌ |
| Persistent registry | ✅ | ❌ | ⚠️ (containers) | ✅ | ❌ | ❌ |
| Event log | ✅ | ❌ | ⚠️ | ⚠️ | ❌ | ❌ |
| Orphan detection | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ |
| Git + IDE hooks | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ |

**The moat:** Nobody else correlates **native + Docker + systemd** under one lease-based model with health probes and proxy export. Every existing tool covers a fragment.

---

## Known limitations

- **Linux only.** macOS and Windows support requires new scanner implementations and alternative kill mechanisms.
- **Event log has no rotation.** `events.jsonl` grows unbounded. `portpilot events` reads the whole file. Fix planned.
- **PID verification on kill.** We trust the recorded PID. PID recycling is rare but possible — a stale lease could kill the wrong process.
- **Docker compose build timeout.** `up -- docker compose up` waits up to 30s for containers to bind. Slow image builds can exceed this.
- **`docker-compose.override.yml` not imported.** Only base compose file read during `import`.
- **Systemd `.socket` units invisible.** Only `.service` units are scanned.
- **Host-network Docker containers invisible.** No `Ports` field in `docker ps` for these.
- **TLS health probes not implemented.** Plain HTTP only. TLS ports get "TCP healthy" fallback.
- **No auth on web UI.** Localhost-only bind — safe unless you port-forward.
- **Tunnels don't auto-clean on backend death.** Killing the app directly (not via `down`) leaves the tunnel alive with 502 responses. Manual `unexpose`.
- **Compose project name from YAML `name:` field not parsed.** Uses `-p` flag or directory name.
- **Event log has no rotation / `read_recent` reads whole file.** Perf risk after weeks of use.
- **Some daemon handlers have no unit tests.** Core is well-tested; daemon is not.

---

## Roadmap

**Layer 3 (differentiators — not yet started):**
- **Sticky per-service ports** — `myapp-web` always on 41000, `myapp-api` always on 41001
- **Team registry** — export project→port map to repo (`.portpilot.json`), teammates get identical layouts
- **Conflict simulator** — `portpilot sim -- docker compose up` — dry-run what would happen
- **Snapshot / restore** — save + restore the entire dev environment state
- **Local DNS** — `myapp.local → 127.0.0.1:41000` via dnsmasq or `/etc/hosts`

**Hardening:**
- Event log rotation + tail-read
- PID verification before kill (read `/proc/<pid>/cmdline`)
- `portpilot doctor` — diagnose daemon, missing binaries, registry health
- macOS support (`lsof`-based scanner)
- Windows support (separate effort — no procfs)
- Integration tests for daemon

**Polish:**
- `portpilot down --all` — stop everything
- `portpilot status` — one-line summary
- `--json` output on all commands
- `portpilot logs <project>` — tail detached logs
- TUI expected_ports indicator
- Compose `--scale` pre-flight check
- Tunnel metrics in `/metrics`

---

## Contributing

Pull requests welcome. For major changes, open an issue first to discuss.

```bash
# Development
git clone https://github.com/awais-profex/portpilot
cd portpilot
cargo build
cargo test

# Run daemon in dev mode
RUST_LOG=debug cargo run -p portpilot-daemon

# Run CLI against it
cargo run -p portpilot list
```

The workspace has three crates:
- `crates/core` — domain types, scanner trait, registry, health, proxy, notifications, tunnel, docker, systemd, import
- `crates/daemon` — Unix socket server, HTTP/SSE server, watcher loop, health loop, docker/systemd scanner tasks, notify task, tunnel manager
- `crates/cli` — CLI, TUI, web UI (embedded HTML), VS Code tasks generator

---

## License
MIT — see `LICENSE` for details.

---

## Acknowledgments

- Built with [ratatui](https://github.com/ratatui-org/ratatui), [tokio](https://tokio.rs/), [axum](https://github.com/tokio-rs/axum), [rusqlite](https://github.com/rusqlite/rusqlite), [serde](https://serde.rs/)
- Inspired by the daily pain of `EADDRINUSE` and the scattered nature of existing tools

---

<p align="center">
  <b>Stop guessing which port is taken. Start managing them.</b><br>
  <sub>PortPilot — one daemon, one view, zero conflicts.</sub>
</p>
