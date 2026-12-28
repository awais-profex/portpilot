use anyhow::Result;
use crossterm::event::{self, Event as CEvent, KeyCode};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use portpilot_core::health::HealthStatus;
use portpilot_core::model::PortEntry;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState};
use ratatui::Terminal;
use std::io;
use std::time::Duration;

use crate::client::{rpc::Request, Client};

pub async fn run() -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let result = inner_loop(&mut terminal).await;

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    result
}

async fn inner_loop(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<()> {
    let client = Client::new();
    let mut state = TableState::default();
    let mut filter = String::new();
    let mut editing_filter = false;

    loop {
        // fetch
        let ports: Vec<PortEntry> = match client.call(Request::ListPorts).await {
            Ok(resp) if resp.ok => serde_json::from_value(resp.payload.unwrap()).unwrap_or_default(),
            _ => vec![],
        };
        let filtered: Vec<&PortEntry> = ports
            .iter()
            .filter(|p| filter.is_empty()
                || p.process_name.contains(&filter)
                || p.port.to_string().contains(&filter)
                || p.project.as_ref().map(|x| x.name.contains(&filter)).unwrap_or(false))
            .collect();

        terminal.draw(|f| {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(5), Constraint::Length(3), Constraint::Length(1)])
                .split(f.size());

            let rows: Vec<Row> = filtered.iter().map(|p| {
                let (h_text, h_style) = match p.health.as_ref() {
                    None => ("—".to_string(), Style::default().fg(Color::DarkGray)),
                    Some(h) => match h.status {
                        HealthStatus::Healthy => match h.http_status {
                            Some(code) => (format!("✓ {code}"), Style::default().fg(Color::Green)),
                            None => (format!("✓ {}ms", h.latency_ms.unwrap_or(0)), Style::default().fg(Color::Green)),
                        },
                        HealthStatus::Degraded => (format!("⚠ {}", h.http_status.unwrap_or(0)), Style::default().fg(Color::Yellow)),
                        HealthStatus::Unhealthy => ("✗".into(), Style::default().fg(Color::Red)),
                        HealthStatus::Unknown => ("?".into(), Style::default().fg(Color::DarkGray)),
                    },
                };
                let (tunnel_text,tunnel_style)=match p.tunnel.as_ref(){Some(t)=>(format!("🌐 {}",t.provider.as_str()),Style::default().fg(Color::Cyan)),None=>("—".to_string(),Style::default().fg(Color::DarkGray))};
                Row::new(vec![
                    Cell::from(p.port.to_string()),
                    Cell::from(p.process_name.clone()),
                    Cell::from(p.pid.map(|x| x.to_string()).unwrap_or("-".into())),
                    Cell::from(p.project.as_ref().map(|x| x.name.clone()).unwrap_or("-".into())),
                    Cell::from(h_text).style(h_style),
                    Cell::from(tunnel_text).style(tunnel_style),
                ])
            }).collect();
            let table = Table::new(
                rows,
                [
                    Constraint::Length(6),
                    Constraint::Length(15),
                    Constraint::Length(8),
                    Constraint::Length(20),
                    Constraint::Length(8),
                    Constraint::Length(14),
                ],
            )
            .header(Row::new(vec!["PORT", "PROCESS", "PID", "PROJECT", "HEALTH", "TUNNEL"])
                .style(Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)))
            .block(Block::default().borders(Borders::ALL).title(" PortPilot "))
            .highlight_style(Style::default().bg(Color::DarkGray));

            f.render_stateful_widget(table, chunks[0], &mut state);

            let filter_p = Paragraph::new(format!("Filter: {}{}", filter, if editing_filter { "_" } else { "" }))
                .block(Block::default().borders(Borders::ALL).title(" / "));
            f.render_widget(filter_p, chunks[1]);

            let help = Paragraph::new(Line::from(vec![
                Span::styled("q", Style::default().fg(Color::Green)), Span::raw(" quit  "),
                Span::styled("k", Style::default().fg(Color::Green)), Span::raw(" kill  "),
                Span::styled("t", Style::default().fg(Color::Green)), Span::raw(" tunnel  "),
                Span::styled("/", Style::default().fg(Color::Green)), Span::raw(" filter  "),
                Span::styled("↑↓", Style::default().fg(Color::Green)), Span::raw(" move"),
            ]));
            f.render_widget(help, chunks[2]);
        })?;

        // events with short timeout so data refreshes
        if event::poll(Duration::from_millis(800))? {
            if let CEvent::Key(k) = event::read()? {
                if editing_filter {
                    match k.code {
                        KeyCode::Esc | KeyCode::Enter => editing_filter = false,
                        KeyCode::Backspace => { filter.pop(); }
                        KeyCode::Char(c) => filter.push(c),
                        _ => {}
                    }
                } else {
                    match k.code {
                        KeyCode::Char('q') => return Ok(()),
                        KeyCode::Char('/') => editing_filter = true,
                        KeyCode::Down => { state.select(state.selected().map(|s| s+1)); }
                        KeyCode::Up => { state.select(state.selected().and_then(|s| s.checked_sub(1))); }
                        KeyCode::Char('t') | KeyCode::Char('T') => {
                            if let Some(idx)=state.selected(){if let Some(p)=filtered.get(idx){let req=if p.tunnel.is_some(){Request::StopTunnel{port:p.port}}else{Request::StartTunnel{port:p.port,provider:None}};let _=client.call(req).await;}}
                        }
                        KeyCode::Char('k') => {
                            if let Some(idx) = state.selected() {
                                if let Some(p) = filtered.get(idx) {
                                    let _ = client.call(Request::Kill {
                                        port: p.port,
                                        signal: crate::client::rpc::KillSignal::Term,
                                    }).await;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}
