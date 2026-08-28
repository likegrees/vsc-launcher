//! Reading `.vscode/tasks.json` and `.vscode/launch.json`.
//!
//! The shapes here mirror VS Code's schemas closely enough to run the common
//! cases, and deliberately keep fields we do not understand rather than
//! failing: an unknown key in someone's task file should not stop the tool.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::jsonc;

/// A single word of a command line. VS Code allows either a bare string or
/// `{ "value": ..., "quoting": ... }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellWord {
    pub value: String,
    /// `escape` (default), `strong` or `weak`.
    pub quoting: Quoting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quoting {
    Escape,
    Strong,
    Weak,
}

impl ShellWord {
    pub fn plain(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            quoting: Quoting::Escape,
        }
    }

    fn from_json(value: &Value) -> Option<Self> {
        match value {
            Value::String(s) => Some(Self::plain(s.clone())),
            Value::Number(n) => Some(Self::plain(n.to_string())),
            Value::Bool(b) => Some(Self::plain(b.to_string())),
            Value::Object(map) => {
                let inner = map.get("value")?.as_str()?.to_string();
                let quoting = match map.get("quoting").and_then(Value::as_str) {
                    Some("strong") => Quoting::Strong,
                    Some("weak") => Quoting::Weak,
                    _ => Quoting::Escape,
                };
                Some(Self {
                    value: inner,
                    quoting,
                })
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    /// `options.shell.executable` — an explicit shell to run `type: shell` in.
    pub shell_executable: Option<String>,
    pub shell_args: Vec<String>,
}

impl Options {
    fn from_json(value: Option<&Value>) -> Self {
        let Some(Value::Object(map)) = value else {
            return Self::default();
        };
        let mut env = BTreeMap::new();
        if let Some(Value::Object(vars)) = map.get("env") {
            for (key, val) in vars {
                if let Some(text) = val.as_str() {
                    env.insert(key.clone(), text.to_string());
                } else if !val.is_null() {
                    env.insert(key.clone(), val.to_string());
                }
            }
        }
        let shell = map.get("shell").and_then(Value::as_object);
        Self {
            cwd: map.get("cwd").and_then(Value::as_str).map(str::to_string),
            env,
            shell_executable: shell
                .and_then(|s| s.get("executable"))
                .and_then(Value::as_str)
                .map(str::to_string),
            shell_args: shell
                .and_then(|s| s.get("args"))
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
        }
    }
}

/// One entry of `tasks.json`, with platform overrides already folded in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub label: String,
    /// `shell`, `process`, `npm`, ... Defaults to `process` when a command is
    /// given without a type, matching VS Code.
    pub task_type: String,
    pub command: Option<ShellWord>,
    pub args: Vec<ShellWord>,
    /// The `script` field of an `npm` task.
    pub script: Option<String>,
    /// The subfolder a detected task belongs to, relative to the workspace
    /// root. `npm` and the other auto-detecting providers use it to name the
    /// directory holding the manifest the task was found in.
    pub path: Option<String>,
    pub options: Options,
    pub group: Option<String>,
    pub is_default_in_group: bool,
    pub detail: Option<String>,
    pub depends_on: Vec<String>,
    /// True when `dependsOrder` is `sequence`.
    pub depends_in_sequence: bool,
    pub is_background: bool,
}

/// One entry of `launch.json`, with platform overrides already folded in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub name: String,
    /// The debugger type: `node`, `python`, `go`, `lldb`, ...
    pub launch_type: String,
    /// `launch` or `attach`.
    pub request: String,
    pub program: Option<String>,
    /// Python's `-m` module form.
    pub module: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub runtime_executable: Option<String>,
    pub runtime_args: Vec<String>,
    pub pre_launch_task: Option<String>,
    pub post_debug_task: Option<String>,
}

/// A `compounds` entry: several launch configurations under one name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compound {
    pub name: String,
    pub configurations: Vec<String>,
    pub pre_launch_task: Option<String>,
}

/// Everything discovered for one workspace.
#[derive(Debug, Clone, Default)]
pub struct Workspace {
    pub root: PathBuf,
    pub tasks: Vec<Task>,
    pub launches: Vec<Launch>,
    pub compounds: Vec<Compound>,
    /// Files that were found, for diagnostics.
    pub sources: Vec<PathBuf>,
}

/// The platform key VS Code uses for overrides on the current OS.
fn platform_key() -> &'static str {
    if cfg!(target_os = "macos") {
        "osx"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

/// Fold `osx` / `linux` / `windows` overrides into the parent object.
///
/// VS Code replaces individual keys rather than the whole entry, and the
/// override block itself is then dropped.
fn apply_platform_overrides(value: &Value, key: &str) -> Value {
    let Value::Object(map) = value else {
        return value.clone();
    };
    let mut merged = map.clone();
    let overrides = merged
        .get(key)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for platform in ["osx", "linux", "windows"] {
        merged.remove(platform);
    }
    for (k, v) in overrides {
        merged.insert(k, v);
    }
    Value::Object(merged)
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| match v {
                Value::String(s) => Some(s.clone()),
                // `dependsOn` entries may be objects when a task lives in
                // another workspace folder; use the task name if present.
                Value::Object(o) => o.get("task").and_then(Value::as_str).map(str::to_string),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn shell_words(value: Option<&Value>) -> Vec<ShellWord> {
    match value {
        Some(Value::Array(items)) => items.iter().filter_map(ShellWord::from_json).collect(),
        // A bare string in `args` is unusual but harmless to accept.
        Some(other) => ShellWord::from_json(other).into_iter().collect(),
        None => Vec::new(),
    }
}

impl Task {
    fn from_json(value: &Value, platform: &str) -> Option<Self> {
        let merged = apply_platform_overrides(value, platform);
        let map = merged.as_object()?;

        // `taskName` is the 0.1.0 spelling of `label`.
        let label = map
            .get("label")
            .or_else(|| map.get("taskName"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                // An npm task with only a `script` is labelled after it.
                map.get("script")
                    .and_then(Value::as_str)
                    .map(|s| format!("npm: {s}"))
            })?;

        let command = map.get("command").and_then(ShellWord::from_json);
        let task_type = map
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| "process".to_string());

        let (group, is_default_in_group) = match map.get("group") {
            Some(Value::String(s)) => (Some(s.clone()), false),
            Some(Value::Object(o)) => (
                o.get("kind").and_then(Value::as_str).map(str::to_string),
                o.get("isDefault").and_then(Value::as_bool).unwrap_or(false),
            ),
            _ => (None, false),
        };

        Some(Self {
            label,
            task_type,
            command,
            args: shell_words(map.get("args")),
            script: map
                .get("script")
                .and_then(Value::as_str)
                .map(str::to_string),
            path: map.get("path").and_then(Value::as_str).map(str::to_string),
            options: Options::from_json(map.get("options")),
            group,
            is_default_in_group,
            detail: map
                .get("detail")
                .and_then(Value::as_str)
                .map(str::to_string),
            depends_on: string_list(map.get("dependsOn")),
            depends_in_sequence: map.get("dependsOrder").and_then(Value::as_str)
                == Some("sequence"),
            is_background: map
                .get("isBackground")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}

impl Launch {
    fn from_json(value: &Value, platform: &str) -> Option<Self> {
        let merged = apply_platform_overrides(value, platform);
        let map = merged.as_object()?;
        let name = map.get("name").and_then(Value::as_str)?.to_string();

        let mut env = BTreeMap::new();
        if let Some(Value::Object(vars)) = map.get("env") {
            for (key, val) in vars {
                match val {
                    Value::String(s) => {
                        env.insert(key.clone(), s.clone());
                    }
                    // `null` means "remove this variable"; nothing else to do
                    // since we start from the inherited environment.
                    Value::Null => {}
                    other => {
                        env.insert(key.clone(), other.to_string());
                    }
                }
            }
        }

        Some(Self {
            name,
            launch_type: map
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            request: map
                .get("request")
                .and_then(Value::as_str)
                .unwrap_or("launch")
                .to_string(),
            program: map
                .get("program")
                .and_then(Value::as_str)
                .map(str::to_string),
            module: map
                .get("module")
                .and_then(Value::as_str)
                .map(str::to_string),
            args: string_list(map.get("args")),
            cwd: map.get("cwd").and_then(Value::as_str).map(str::to_string),
            env,
            runtime_executable: map
                .get("runtimeExecutable")
                .and_then(Value::as_str)
                .map(str::to_string),
            runtime_args: string_list(map.get("runtimeArgs")),
            pre_launch_task: map
                .get("preLaunchTask")
                .and_then(Value::as_str)
                .map(str::to_string),
            post_debug_task: map
                .get("postDebugTask")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }
}

impl Compound {
    fn from_json(value: &Value) -> Option<Self> {
        let map = value.as_object()?;
        Some(Self {
            name: map.get("name").and_then(Value::as_str)?.to_string(),
            configurations: string_list(map.get("configurations")),
            pre_launch_task: map
                .get("preLaunchTask")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }
}

#[derive(Debug, Deserialize)]
struct RawFile {
    #[serde(default)]
    tasks: Vec<Value>,
    #[serde(default)]
    configurations: Vec<Value>,
    #[serde(default)]
    compounds: Vec<Value>,
}

impl Workspace {
    /// Walk up from `start` looking for a `.vscode` directory that holds a
    /// `tasks.json` or `launch.json`, and load what is there.
    pub fn discover(start: &Path) -> Result<Option<Self>> {
        let Some(root) = find_workspace_root(start) else {
            return Ok(None);
        };
        Self::load(&root).map(Some)
    }

    /// Load the `.vscode` files of a known workspace root.
    pub fn load(root: &Path) -> Result<Self> {
        Self::load_for_platform(root, platform_key())
    }

    fn load_for_platform(root: &Path, platform: &str) -> Result<Self> {
        let mut workspace = Self {
            root: root.to_path_buf(),
            ..Default::default()
        };

        let tasks_path = root.join(".vscode/tasks.json");
        if tasks_path.is_file() {
            let raw = read_file(&tasks_path)?;
            workspace.tasks.extend(
                raw.tasks
                    .iter()
                    .filter_map(|t| Task::from_json(t, platform)),
            );
            workspace.sources.push(tasks_path);
        }

        let launch_path = root.join(".vscode/launch.json");
        if launch_path.is_file() {
            let raw = read_file(&launch_path)?;
            workspace.launches.extend(
                raw.configurations
                    .iter()
                    .filter_map(|c| Launch::from_json(c, platform)),
            );
            workspace
                .compounds
                .extend(raw.compounds.iter().filter_map(Compound::from_json));
            workspace.sources.push(launch_path);
        }

        Ok(workspace)
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty() && self.launches.is_empty() && self.compounds.is_empty()
    }

    pub fn task(&self, label: &str) -> Option<&Task> {
        self.tasks.iter().find(|t| t.label == label)
    }

    pub fn launch(&self, name: &str) -> Option<&Launch> {
        self.launches.iter().find(|l| l.name == name)
    }

    pub fn compound(&self, name: &str) -> Option<&Compound> {
        self.compounds.iter().find(|c| c.name == name)
    }
}

fn read_file(path: &Path) -> Result<RawFile> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let value: Value =
        jsonc::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    // Accept a bare array as the whole file, which some older task files use.
    let value = match value {
        Value::Array(tasks) => {
            let mut map = Map::new();
            map.insert("tasks".to_string(), Value::Array(tasks));
            Value::Object(map)
        }
        other => other,
    };
    serde_json::from_value(value).with_context(|| format!("reading {}", path.display()))
}

/// Find the nearest ancestor of `start` (inclusive) whose `.vscode` directory
/// contains a `tasks.json` or `launch.json`.
pub fn find_workspace_root(start: &Path) -> Option<PathBuf> {
    let mut current = Some(start);
    while let Some(dir) = current {
        let vscode = dir.join(".vscode");
        if vscode.join("tasks.json").is_file() || vscode.join("launch.json").is_file() {
            return Some(dir.to_path_buf());
        }
        current = dir.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn workspace_with(tasks: Option<&str>, launch: Option<&str>) -> (TempDir, Workspace) {
        let dir = TempDir::new().unwrap();
        let vscode = dir.path().join(".vscode");
        fs::create_dir_all(&vscode).unwrap();
        if let Some(text) = tasks {
            fs::write(vscode.join("tasks.json"), text).unwrap();
        }
        if let Some(text) = launch {
            fs::write(vscode.join("launch.json"), text).unwrap();
        }
        let workspace = Workspace::load_for_platform(dir.path(), "osx").unwrap();
        (dir, workspace)
    }

    fn tasks_of(text: &str) -> Vec<Task> {
        workspace_with(Some(text), None).1.tasks
    }

    fn launches_of(text: &str) -> Vec<Launch> {
        workspace_with(None, Some(text)).1.launches
    }

    #[test]
    fn reads_a_simple_shell_task() {
        let tasks = tasks_of(
            r#"{
              "version": "2.0.0",
              "tasks": [
                { "label": "build", "type": "shell", "command": "cargo", "args": ["build"] }
              ]
            }"#,
        );
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].label, "build");
        assert_eq!(tasks[0].task_type, "shell");
        assert_eq!(tasks[0].command, Some(ShellWord::plain("cargo")));
        assert_eq!(tasks[0].args, vec![ShellWord::plain("build")]);
    }

    #[test]
    fn reads_tasks_containing_comments_and_trailing_commas() {
        let tasks = tasks_of(
            r#"{
              // the tasks for this project
              "version": "2.0.0",
              "tasks": [
                { "label": "test", "command": "cargo", "args": ["test",], },
              ],
            }"#,
        );
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].label, "test");
    }

    #[test]
    fn reads_the_folder_of_a_detected_task() {
        let tasks = tasks_of(r#"{"tasks": [{"type": "npm", "script": "dev", "path": "frontend"}]}"#);
        assert_eq!(tasks[0].path.as_deref(), Some("frontend"));
    }

    #[test]
    fn defaults_task_type_to_process() {
        let tasks = tasks_of(r#"{"tasks": [{"label": "a", "command": "ls"}]}"#);
        assert_eq!(tasks[0].task_type, "process");
    }

    #[test]
    fn accepts_the_legacy_task_name_field() {
        let tasks = tasks_of(r#"{"tasks": [{"taskName": "legacy", "command": "ls"}]}"#);
        assert_eq!(tasks[0].label, "legacy");
    }

    #[test]
    fn reads_quoted_command_objects() {
        let tasks = tasks_of(
            r#"{"tasks": [{
                "label": "q",
                "command": {"value": "my program", "quoting": "strong"},
                "args": [{"value": "a b", "quoting": "weak"}, "plain"]
            }]}"#,
        );
        assert_eq!(tasks[0].command.as_ref().unwrap().value, "my program");
        assert_eq!(tasks[0].command.as_ref().unwrap().quoting, Quoting::Strong);
        assert_eq!(tasks[0].args[0].quoting, Quoting::Weak);
        assert_eq!(tasks[0].args[1].quoting, Quoting::Escape);
    }

    #[test]
    fn reads_task_options() {
        let tasks = tasks_of(
            r#"{"tasks": [{
                "label": "a", "command": "ls",
                "options": {
                    "cwd": "${workspaceFolder}/sub",
                    "env": {"RUST_LOG": "debug"},
                    "shell": {"executable": "/bin/zsh", "args": ["-lc"]}
                }
            }]}"#,
        );
        let options = &tasks[0].options;
        assert_eq!(options.cwd.as_deref(), Some("${workspaceFolder}/sub"));
        assert_eq!(options.env.get("RUST_LOG").unwrap(), "debug");
        assert_eq!(options.shell_executable.as_deref(), Some("/bin/zsh"));
        assert_eq!(options.shell_args, vec!["-lc"]);
    }

    #[test]
    fn reads_group_in_both_spellings() {
        let tasks = tasks_of(
            r#"{"tasks": [
                {"label": "a", "command": "x", "group": "test"},
                {"label": "b", "command": "x", "group": {"kind": "build", "isDefault": true}}
            ]}"#,
        );
        assert_eq!(tasks[0].group.as_deref(), Some("test"));
        assert!(!tasks[0].is_default_in_group);
        assert_eq!(tasks[1].group.as_deref(), Some("build"));
        assert!(tasks[1].is_default_in_group);
    }

    #[test]
    fn reads_depends_on_as_string_or_array() {
        let tasks = tasks_of(
            r#"{"tasks": [
                {"label": "a", "command": "x", "dependsOn": "b"},
                {"label": "c", "command": "x", "dependsOn": ["a", "b"], "dependsOrder": "sequence"}
            ]}"#,
        );
        assert_eq!(tasks[0].depends_on, vec!["b"]);
        assert!(!tasks[0].depends_in_sequence);
        assert_eq!(tasks[1].depends_on, vec!["a", "b"]);
        assert!(tasks[1].depends_in_sequence);
    }

    #[test]
    fn applies_platform_overrides_for_the_current_os() {
        let dir = TempDir::new().unwrap();
        let vscode = dir.path().join(".vscode");
        fs::create_dir_all(&vscode).unwrap();
        fs::write(
            vscode.join("tasks.json"),
            r#"{"tasks": [{
                "label": "a", "command": "default", "args": ["base"],
                "osx": {"command": "mac"},
                "windows": {"command": "win"},
                "linux": {"command": "tux"}
            }]}"#,
        )
        .unwrap();

        let osx = Workspace::load_for_platform(dir.path(), "osx").unwrap();
        assert_eq!(osx.tasks[0].command, Some(ShellWord::plain("mac")));
        // Keys absent from the override block are kept from the parent.
        assert_eq!(osx.tasks[0].args, vec![ShellWord::plain("base")]);

        let linux = Workspace::load_for_platform(dir.path(), "linux").unwrap();
        assert_eq!(linux.tasks[0].command, Some(ShellWord::plain("tux")));
    }

    #[test]
    fn skips_entries_without_a_usable_name() {
        let tasks = tasks_of(r#"{"tasks": [{"command": "ls"}, {"label": "ok", "command": "ls"}]}"#);
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].label, "ok");
    }

    #[test]
    fn names_an_npm_task_after_its_script() {
        let tasks = tasks_of(r#"{"tasks": [{"type": "npm", "script": "dev"}]}"#);
        assert_eq!(tasks[0].label, "npm: dev");
        assert_eq!(tasks[0].script.as_deref(), Some("dev"));
    }

    #[test]
    fn reads_a_bare_array_task_file() {
        let tasks = tasks_of(r#"[{"label": "a", "command": "ls"}]"#);
        assert_eq!(tasks[0].label, "a");
    }

    #[test]
    fn reads_launch_configurations() {
        let launches = launches_of(
            r#"{
              "version": "0.2.0",
              "configurations": [{
                "name": "Launch app",
                "type": "node",
                "request": "launch",
                "program": "${workspaceFolder}/src/app.js",
                "args": ["--port", "3000"],
                "cwd": "${workspaceFolder}",
                "env": {"NODE_ENV": "development"},
                "preLaunchTask": "build"
              }]
            }"#,
        );
        assert_eq!(launches.len(), 1);
        let launch = &launches[0];
        assert_eq!(launch.name, "Launch app");
        assert_eq!(launch.launch_type, "node");
        assert_eq!(launch.request, "launch");
        assert_eq!(
            launch.program.as_deref(),
            Some("${workspaceFolder}/src/app.js")
        );
        assert_eq!(launch.args, vec!["--port", "3000"]);
        assert_eq!(launch.env.get("NODE_ENV").unwrap(), "development");
        assert_eq!(launch.pre_launch_task.as_deref(), Some("build"));
    }

    #[test]
    fn defaults_launch_request_to_launch() {
        let launches = launches_of(r#"{"configurations": [{"name": "a", "type": "node"}]}"#);
        assert_eq!(launches[0].request, "launch");
    }

    #[test]
    fn ignores_null_env_entries_in_launch_configs() {
        let launches = launches_of(
            r#"{"configurations": [{"name": "a", "env": {"KEEP": "1", "DROP": null}}]}"#,
        );
        assert_eq!(launches[0].env.len(), 1);
        assert!(launches[0].env.contains_key("KEEP"));
    }

    #[test]
    fn reads_compounds() {
        let (_dir, workspace) = workspace_with(
            None,
            Some(
                r#"{
                  "configurations": [{"name": "a"}, {"name": "b"}],
                  "compounds": [{"name": "both", "configurations": ["a", "b"]}]
                }"#,
            ),
        );
        assert_eq!(workspace.compounds.len(), 1);
        assert_eq!(workspace.compounds[0].name, "both");
        assert_eq!(workspace.compounds[0].configurations, vec!["a", "b"]);
    }

    #[test]
    fn reads_both_files_together() {
        let (_dir, workspace) = workspace_with(
            Some(r#"{"tasks": [{"label": "build", "command": "cargo"}]}"#),
            Some(r#"{"configurations": [{"name": "Run", "type": "node"}]}"#),
        );
        assert_eq!(workspace.tasks.len(), 1);
        assert_eq!(workspace.launches.len(), 1);
        assert_eq!(workspace.sources.len(), 2);
        assert!(!workspace.is_empty());
    }

    #[test]
    fn is_empty_when_the_files_declare_nothing() {
        let (_dir, workspace) = workspace_with(Some(r#"{"version": "2.0.0"}"#), None);
        assert!(workspace.is_empty());
    }

    #[test]
    fn reports_the_file_that_failed_to_parse() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join(".vscode")).unwrap();
        fs::write(dir.path().join(".vscode/tasks.json"), "{ not json").unwrap();
        let err = Workspace::load(dir.path()).unwrap_err();
        assert!(format!("{err:#}").contains("tasks.json"), "got: {err:#}");
    }

    #[test]
    fn finds_the_workspace_root_from_a_nested_directory() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join(".vscode")).unwrap();
        fs::write(dir.path().join(".vscode/tasks.json"), r#"{"tasks": []}"#).unwrap();
        let nested = dir.path().join("src/deep/nested");
        fs::create_dir_all(&nested).unwrap();

        let found = find_workspace_root(&nested).unwrap();
        assert_eq!(
            found.canonicalize().unwrap(),
            dir.path().canonicalize().unwrap()
        );
    }

    #[test]
    fn ignores_a_vscode_directory_without_either_file() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join(".vscode")).unwrap();
        fs::write(dir.path().join(".vscode/settings.json"), "{}").unwrap();
        assert!(find_workspace_root(dir.path()).is_none());
    }

    #[test]
    fn discover_returns_none_when_there_is_no_workspace() {
        let dir = TempDir::new().unwrap();
        assert!(Workspace::discover(dir.path()).unwrap().is_none());
    }

    #[test]
    fn looks_up_entries_by_name() {
        let (_dir, workspace) = workspace_with(
            Some(r#"{"tasks": [{"label": "build", "command": "cargo"}]}"#),
            Some(r#"{"configurations": [{"name": "Run", "type": "node"}]}"#),
        );
        assert!(workspace.task("build").is_some());
        assert!(workspace.task("nope").is_none());
        assert!(workspace.launch("Run").is_some());
    }
}
