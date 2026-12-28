use crate::model::Event;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoggedEvent {
    pub ts: DateTime<Utc>,
    pub event: Event,
}

pub struct EventLog { path: PathBuf }

impl EventLog {
    pub fn new(path: impl Into<PathBuf>) -> Self { Self { path: path.into() } }
    pub fn path(&self) -> &Path { &self.path }

    pub fn append(&self, event: &Event) -> Result<()> {
        if let Some(parent) = self.path.parent() { std::fs::create_dir_all(parent)?; }
        let mut file = OpenOptions::new().create(true).append(true).open(&self.path)?;
        let entry = LoggedEvent { ts: Utc::now(), event: event.clone() };
        serde_json::to_writer(&mut file, &entry)?;
        writeln!(file)?;
        Ok(())
    }

    pub fn read_recent(&self, limit: usize) -> Result<Vec<LoggedEvent>> {
        if limit == 0 { return Ok(Vec::new()); }
        let content = match std::fs::read_to_string(&self.path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let lines: Vec<&str> = content.lines().collect();
        let start = lines.len().saturating_sub(limit);
        Ok(lines[start..].iter().filter_map(|line| serde_json::from_str(line).ok()).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Event;

    fn temp_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("portpilot-{label}-{}-{}.jsonl", std::process::id(), Utc::now().timestamp_nanos_opt().unwrap_or_default()))
    }
    fn sample() -> Event { Event::PortClosed { port: 3000, pid: Some(42) } }

    #[test]
    fn append_and_read_recent() {
        let path = temp_path("events");
        let log = EventLog::new(&path);
        for _ in 0..5 { log.append(&sample()).unwrap(); }
        assert_eq!(log.read_recent(3).unwrap().len(), 3);
        std::fs::remove_file(path).ok();
    }
    #[test]
    fn missing_file_is_empty() {
        assert!(EventLog::new(temp_path("missing")).read_recent(10).unwrap().is_empty());
    }
    #[test]
    fn corrupt_lines_are_skipped() {
        let path = temp_path("corrupt");
        std::fs::write(&path, "not json\n").unwrap();
        assert!(EventLog::new(&path).read_recent(10).unwrap().is_empty());
        std::fs::remove_file(path).ok();
    }
}
