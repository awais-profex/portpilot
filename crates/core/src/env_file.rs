use std::collections::HashMap;
use std::path::Path;

/// Parse .env-style content. Last duplicate wins; values may contain '='.
pub fn parse_env(content: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, raw_value)) = line.split_once('=') else { continue };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let mut value = raw_value.trim().to_string();
        if value.len() >= 2 {
            let bytes = value.as_bytes();
            let first = bytes[0] as char;
            let last = bytes[bytes.len() - 1] as char;
            if (first == '"' && last == '"') || (first == '\'' && last == '\'') {
                value = value[1..value.len() - 1].to_string();
            }
        }
        out.insert(key.to_string(), value);
    }
    out
}

/// Load .env followed by .env.local, with .env.local taking precedence.
pub fn load_env_files(project_root: &Path) -> HashMap<String, String> {
    let mut merged = HashMap::new();
    for name in [".env", ".env.local"] {
        if let Ok(content) = std::fs::read_to_string(project_root.join(name)) {
            merged.extend(parse_env(&content));
        }
    }
    merged
}

/// Resolve process override first, then .env.local, then .env.
pub fn resolve_preferred_port(project_root: &Path) -> Option<(u16, &'static str)> {
    if let Ok(value) = std::env::var("PORTPILOT_PORT") {
        if let Ok(port) = value.parse::<u16>() {
            if port > 0 {
                return Some((port, "PORTPILOT_PORT env"));
            }
        }
    }
    if let Ok(content) = std::fs::read_to_string(project_root.join(".env.local")) {
        if let Some(port) = parse_port(&content) {
            return Some((port, ".env.local"));
        }
    }
    if let Ok(content) = std::fs::read_to_string(project_root.join(".env")) {
        if let Some(port) = parse_port(&content) {
            return Some((port, ".env"));
        }
    }
    None
}

fn parse_port(content: &str) -> Option<u16> {
    let value = parse_env(content);
    let port = value.get("PORT")?.parse::<u16>().ok()?;
    if port == 0 { None } else { Some(port) }
}

/// Update the first plain PORT= line or append one; preserve other lines.
pub fn write_env_port(path: &Path, port: u16) -> std::io::Result<()> {
    let content = std::fs::read_to_string(path).unwrap_or_default();
    let mut out = String::new();
    let mut replaced = false;
    for line in content.lines() {
        if !replaced && line.trim_start().starts_with("PORT=") {
            out.push_str(&format!("PORT={port}\n"));
            replaced = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !replaced {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("PORT={port}\n"));
    }
    std::fs::write(path, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_comments_quotes_and_equals() {
        let values = parse_env("# ignored\nPORT=\"3000\"\nURL=http://x=a\n");
        assert_eq!(values.get("PORT").map(String::as_str), Some("3000"));
        assert_eq!(values.get("URL").map(String::as_str), Some("http://x=a"));
    }

    #[test]
    fn last_duplicate_wins() {
        let values = parse_env("PORT=3000\nPORT=4000\n");
        assert_eq!(values.get("PORT").map(String::as_str), Some("4000"));
    }

    #[test]
    fn writes_port_and_preserves_other_lines() {
        let dir = std::env::temp_dir().join(format!("portpilot-env-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".env");
        std::fs::write(&path, "A=b\nPORT=3000\nB=c\n").unwrap();
        write_env_port(&path, 41000).unwrap();
        let got = std::fs::read_to_string(&path).unwrap();
        assert!(got.contains("A=b"));
        assert!(got.contains("PORT=41000"));
        assert!(got.contains("B=c"));
        assert!(!got.contains("PORT=3000"));
        std::fs::remove_dir_all(dir).ok();
    }
}
