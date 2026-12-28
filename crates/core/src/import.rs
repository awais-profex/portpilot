use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ImportSource {
    DockerCompose,
    PackageJson,
    CargoToml,
    PyprojectToml,
    EnvFile,
}

impl ImportSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DockerCompose => "docker-compose",
            Self::PackageJson => "package.json",
            Self::CargoToml => "Cargo.toml",
            Self::PyprojectToml => "pyproject.toml",
            Self::EnvFile => ".env",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImportedPort {
    pub port: u16,
    pub source: ImportSource,
    /// Human-readable location, e.g. "services.web.ports[0]" or "scripts.dev".
    pub detail: String,
}

/// Parse recognized project configuration files without invoking external tools.
pub fn import_from_project(root: &Path) -> Vec<ImportedPort> {
    let mut out = Vec::new();

    for name in ["docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml"] {
        let path = root.join(name);
        if path.is_file() {
            if let Ok(content) = std::fs::read_to_string(&path) {
                out.extend(parse_compose_yaml(&content));
            }
            break;
        }
    }

    let package_path = root.join("package.json");
    if let Ok(content) = std::fs::read_to_string(package_path) {
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(&content) {
            out.extend(parse_package_json(&json));
        }
    }

    let cargo_path = root.join("Cargo.toml");
    if let Ok(content) = std::fs::read_to_string(cargo_path) {
        out.extend(parse_cargo_toml(&content));
    }

    let pyproject_path = root.join("pyproject.toml");
    if let Ok(content) = std::fs::read_to_string(pyproject_path) {
        out.extend(parse_pyproject_toml(&content));
    }

    for name in [".env", ".env.local"] {
        if let Ok(content) = std::fs::read_to_string(root.join(name)) {
            if let Some(port) = crate::env_file::parse_env(&content)
                .get("PORT")
                .and_then(|value| value.parse::<u16>().ok())
                .filter(|port| *port > 0)
            {
                out.push(ImportedPort {
                    port,
                    source: ImportSource::EnvFile,
                    detail: name.to_owned(),
                });
            }
        }
    }

    let mut seen = HashSet::new();
    out.retain(|entry| seen.insert((entry.port, entry.source.clone(), entry.detail.clone())));
    out
}

fn parse_compose_yaml(content: &str) -> Vec<ImportedPort> {
    let mut out = Vec::new();
    let Ok(value) = serde_yaml::from_str::<serde_yaml::Value>(content) else {
        return out;
    };
    let Some(services) = value.get("services").and_then(serde_yaml::Value::as_mapping) else {
        return out;
    };

    for (name, service) in services {
        let Some(service_name) = name.as_str() else { continue };
        let Some(ports) = service.get("ports").and_then(serde_yaml::Value::as_sequence) else {
            continue;
        };
        for (index, entry) in ports.iter().enumerate() {
            let parsed = match entry {
                serde_yaml::Value::String(spec) => extract_host_port_string(spec),
                serde_yaml::Value::Mapping(mapping) => mapping
                    .get(&serde_yaml::Value::String("published".to_owned()))
                    .and_then(|value| match value {
                        serde_yaml::Value::Number(number) => number.as_u64(),
                        serde_yaml::Value::String(value) => value.parse::<u64>().ok(),
                        _ => None,
                    })
                    .and_then(|number| u16::try_from(number).ok())
                    .filter(|port| *port > 0),
                // A single numeric Compose short-form port is the container
                // target, not a deterministic published host port.
                _ => None,
            };
            if let Some(port) = parsed {
                let suffix = if matches!(entry, serde_yaml::Value::Mapping(_)) {
                    ".published"
                } else {
                    ""
                };
                out.push(ImportedPort {
                    port,
                    source: ImportSource::DockerCompose,
                    detail: format!("services.{service_name}.ports[{index}]{suffix}"),
                });
            }
        }
    }
    out
}

/// Return a deterministic host port from Compose short syntax. A one-part
/// spec such as "80" requests an ephemeral host port and is intentionally ignored.
fn extract_host_port_string(spec: &str) -> Option<u16> {
    let spec = spec.split('/').next().unwrap_or(spec);
    let parts: Vec<&str> = spec.split(':').collect();
    let host = match parts.as_slice() {
        [host, _container] => *host,
        [_ip, host, _container] => *host,
        _ => return None,
    };
    host.parse::<u16>().ok().filter(|port| *port > 0)
}

fn parse_package_json(json: &serde_json::Value) -> Vec<ImportedPort> {
    let mut out = Vec::new();
    let Some(scripts) = json.get("scripts").and_then(serde_json::Value::as_object) else {
        return out;
    };
    for (name, command) in scripts {
        let Some(command) = command.as_str() else { continue };
        if let Some(port) = extract_port_from_command(command) {
            out.push(ImportedPort {
                port,
                source: ImportSource::PackageJson,
                detail: format!("scripts.{name}"),
            });
        }
    }
    out
}

fn extract_port_from_command(command: &str) -> Option<u16> {
    let tokens: Vec<&str> = command.split_whitespace().collect();
    for (index, token) in tokens.iter().enumerate() {
        let candidate = if *token == "--port" || *token == "-p" {
            tokens.get(index + 1).and_then(|value| value.parse::<u16>().ok())
        } else if let Some(value) = token.strip_prefix("--port=") {
            value.parse::<u16>().ok()
        } else if let Some(value) = token.strip_prefix("PORT=") {
            value.parse::<u16>().ok()
        } else {
            None
        };
        if let Some(port) = candidate.filter(|port| *port > 0) {
            return Some(port);
        }
    }
    None
}

fn parse_cargo_toml(content: &str) -> Vec<ImportedPort> {
    let Ok(value) = toml::from_str::<toml::Value>(content) else {
        return Vec::new();
    };
    parse_toml_portpilot_section(
        value.get("package").and_then(|value| value.get("metadata"))
            .and_then(|value| value.get("portpilot")),
        ImportSource::CargoToml,
        "package.metadata.portpilot",
    )
}

fn parse_pyproject_toml(content: &str) -> Vec<ImportedPort> {
    let Ok(value) = toml::from_str::<toml::Value>(content) else {
        return Vec::new();
    };
    parse_toml_portpilot_section(
        value.get("tool").and_then(|value| value.get("portpilot")),
        ImportSource::PyprojectToml,
        "tool.portpilot",
    )
}

fn parse_toml_portpilot_section(
    section: Option<&toml::Value>,
    source: ImportSource,
    prefix: &str,
) -> Vec<ImportedPort> {
    let mut out = Vec::new();
    let Some(section) = section else { return out };
    if let Some(ports) = section.get("ports").and_then(toml::Value::as_array) {
        for (index, value) in ports.iter().enumerate() {
            if let Some(port) = value.as_integer()
                .and_then(|value| u16::try_from(value).ok())
                .filter(|port| *port > 0)
            {
                out.push(ImportedPort {
                    port,
                    source: source.clone(),
                    detail: format!("{prefix}.ports[{index}]"),
                });
            }
        }
    }
    if let Some(port) = section.get("default_port").and_then(toml::Value::as_integer)
        .and_then(|value| u16::try_from(value).ok())
        .filter(|port| *port > 0)
    {
        out.push(ImportedPort {
            port,
            source,
            detail: format!("{prefix}.default_port"),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_extracts_fixed_host_ports_and_ignores_ephemeral() {
        let yaml = r#"
services:
  web:
    ports:
      - "8000:80"
      - "8001:8080/tcp"
      - "127.0.0.1:8002:80"
      - "80"
      - target: 3000
        published: 8100
"#;
        let ports = parse_compose_yaml(yaml);
        let numbers: Vec<u16> = ports.iter().map(|entry| entry.port).collect();
        assert_eq!(numbers, vec![8000, 8001, 8002, 8100]);
    }

    #[test]
    fn compose_malformed_yaml_is_ignored() {
        assert!(parse_compose_yaml("not valid: [yaml").is_empty());
    }

    #[test]
    fn package_json_extracts_common_port_flags() {
        let json: serde_json::Value = serde_json::from_str(
            r#"{"scripts":{"dev":"next dev -p 3000","start":"PORT=3001 node server.js","vite":"vite --port 3002","custom":"node app.js --port=3003","format":"prettier -p *.md"}}"#,
        ).unwrap();
        let ports = parse_package_json(&json);
        let numbers: Vec<u16> = ports.iter().map(|entry| entry.port).collect();
        assert_eq!(numbers, vec![3000, 3001, 3002, 3003]);
    }

    #[test]
    fn cargo_and_pyproject_metadata_are_read() {
        let cargo = r#"
[package]
name = "demo"
version = "0.1.0"
[package.metadata.portpilot]
ports = [41000, 41001]
default_port = 41002
"#;
        let python = r#"
[tool.portpilot]
ports = [9000]
default_port = 9001
"#;
        assert_eq!(parse_cargo_toml(cargo).iter().map(|entry| entry.port).collect::<Vec<_>>(), vec![41000, 41001, 41002]);
        assert_eq!(parse_pyproject_toml(python).iter().map(|entry| entry.port).collect::<Vec<_>>(), vec![9000, 9001]);
    }

    #[test]
    fn env_and_project_sources_are_combined() {
        let dir = std::env::temp_dir().join(format!("portpilot-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("docker-compose.yml"), "services:\n  web:\n    ports:\n      - \"8000:80\"\n").unwrap();
        std::fs::write(dir.join("package.json"), r#"{"scripts":{"dev":"node app.js --port 8001"}}"#).unwrap();
        std::fs::write(dir.join(".env"), "PORT=8002\n").unwrap();
        let imported = import_from_project(&dir);
        let numbers: HashSet<u16> = imported.iter().map(|entry| entry.port).collect();
        assert_eq!(numbers, HashSet::from([8000, 8001, 8002]));
        std::fs::remove_dir_all(dir).ok();
    }
}
