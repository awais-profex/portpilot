use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub fn vscode_tasks(dev_cmd: Option<&str>) -> Vec<Value> {
    let start_command = match dev_cmd {
        Some(command) if !command.trim().is_empty() => format!("portpilot up -d -- {command}"),
        _ => "echo 'Edit this task in .vscode/tasks.json: replace this echo with: portpilot up -d -- <your dev command>'".to_owned(),
    };
    let presentation = json!({"reveal":"always","panel":"shared","clear":true});
    vec![
        json!({"label":"portpilot: start dev server","type":"shell","command":start_command,"problemMatcher":[],"presentation":presentation}),
        json!({"label":"portpilot: down","type":"shell","command":"portpilot down","problemMatcher":[],"presentation":presentation}),
        json!({"label":"portpilot: restart","type":"shell","command":"portpilot restart","problemMatcher":[],"presentation":presentation}),
        json!({"label":"portpilot: list","type":"shell","command":"portpilot list","problemMatcher":[],"presentation":presentation}),
        json!({"label":"portpilot: current port","type":"shell","command":"portpilot project-port --exit-code 2>/dev/null || echo '(no port assigned)'","problemMatcher":[],"presentation":presentation}),
        json!({"label":"portpilot: claim port (for debug)","type":"shell","command":"portpilot claim --write-env","problemMatcher":[],"presentation":presentation}),
        json!({"label":"portpilot: orphans","type":"shell","command":"portpilot orphans","problemMatcher":[],"presentation":presentation}),
        json!({"label":"portpilot: events","type":"shell","command":"portpilot events --limit 20","problemMatcher":[],"presentation":presentation}),
    ]
}

pub fn merge_tasks_json(existing: Option<Value>, ours: Vec<Value>) -> Value {
    let mut root = existing.unwrap_or_else(|| json!({}));
    if !root.is_object() { root = json!({}); }
    if root.get("version").is_none() { root["version"] = json!("2.0.0"); }
    if root.get("tasks").and_then(Value::as_array).is_none() { root["tasks"] = json!([]); }
    let tasks = root["tasks"].as_array_mut().expect("tasks array initialized");
    let existing_labels: HashSet<String> = tasks.iter()
        .filter_map(|task| task.get("label").and_then(Value::as_str).map(str::to_owned))
        .collect();
    for task in ours {
        if let Some(label) = task.get("label").and_then(Value::as_str) {
            if !existing_labels.contains(label) { tasks.push(task); }
        }
    }
    root
}

pub fn remove_portpilot_tasks(root: &mut Value) -> usize {
    let Some(tasks) = root.get_mut("tasks").and_then(Value::as_array_mut) else { return 0; };
    let before = tasks.len();
    tasks.retain(|task| !task.get("label").and_then(Value::as_str)
        .map(|label| label.starts_with("portpilot:")).unwrap_or(false));
    before - tasks.len()
}

pub fn count_portpilot_tasks(root: &Value) -> usize {
    root.get("tasks").and_then(Value::as_array).map(|tasks| tasks.iter()
        .filter(|task| task.get("label").and_then(Value::as_str)
            .map(|label| label.starts_with("portpilot:")).unwrap_or(false)).count())
        .unwrap_or(0)
}

pub fn tasks_json_path(cwd: &Path) -> PathBuf {
    cwd.join(".vscode").join("tasks.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_eight_tasks() { assert_eq!(vscode_tasks(None).len(), 8); }

    #[test]
    fn merges_without_losing_user_tasks() {
        let existing = json!({"version":"2.0.0","tasks":[{"label":"my build","command":"make"}]});
        let merged = merge_tasks_json(Some(existing), vscode_tasks(Some("npm run dev")));
        assert_eq!(merged["tasks"].as_array().unwrap().len(), 9);
        assert_eq!(merged["tasks"][0]["label"], "my build");
    }

    #[test]
    fn rerun_is_idempotent_and_preserves_customized_task() {
        let first = merge_tasks_json(None, vscode_tasks(None));
        let mut customized = first.clone();
        customized["tasks"][0]["command"] = json!("echo my customized start");
        let second = merge_tasks_json(Some(customized), vscode_tasks(Some("npm run dev")));
        assert_eq!(second["tasks"].as_array().unwrap().len(), 8);
        assert_eq!(second["tasks"][0]["command"], "echo my customized start");
    }

    #[test]
    fn remove_only_portpilot_tasks() {
        let mut root = json!({"tasks":[
            {"label":"user build"},{"label":"portpilot: list"},{"label":"portpilot: down"},
            {"label":"user test"}
        ]});
        assert_eq!(remove_portpilot_tasks(&mut root), 2);
        assert_eq!(root["tasks"].as_array().unwrap().len(), 2);
    }
}
