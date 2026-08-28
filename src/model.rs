//! The flat list of things a user can pick or name on the command line.

use crate::config::{Launch, Task, Workspace};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Launch,
    Compound,
    Task,
}

impl Kind {
    /// Short label shown beside each entry.
    pub fn tag(self) -> &'static str {
        match self {
            Kind::Launch => "launch",
            Kind::Compound => "compound",
            Kind::Task => "task",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runnable {
    pub name: String,
    pub kind: Kind,
    /// One-line summary of what it will run.
    pub detail: String,
    /// `build` / `test` for tasks that declare a group.
    pub group: Option<String>,
}

fn ellipsize(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let kept: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", kept.trim_end())
}

/// Collapse the `${...}` noise so the picker stays readable without needing
/// the variables resolved.
fn shorten(text: &str) -> String {
    text.replace("${workspaceFolder}/", "")
        .replace("${workspaceFolder}", ".")
}

impl Runnable {
    pub fn from_task(task: &Task) -> Self {
        let detail = if let Some(explicit) = &task.detail {
            explicit.clone()
        } else if let Some(script) = &task.script {
            format!("npm run {script}")
        } else if let Some(command) = &task.command {
            let mut line = command.value.clone();
            for arg in &task.args {
                line.push(' ');
                line.push_str(&arg.value);
            }
            line
        } else if !task.depends_on.is_empty() {
            task.depends_on.join(", ")
        } else {
            String::new()
        };

        Self {
            name: task.label.clone(),
            kind: Kind::Task,
            detail: ellipsize(&shorten(&detail), 60),
            group: task.group.clone(),
        }
    }

    pub fn from_launch(launch: &Launch) -> Self {
        let target = launch
            .program
            .as_deref()
            .or(launch.module.as_deref())
            .or(launch.runtime_executable.as_deref())
            .unwrap_or("");
        let detail = match (launch.launch_type.as_str(), target) {
            ("", "") => String::new(),
            (kind, "") => kind.to_string(),
            ("", target) => target.to_string(),
            (kind, target) => format!("{kind} · {target}"),
        };

        Self {
            name: launch.name.clone(),
            kind: Kind::Launch,
            detail: ellipsize(&shorten(&detail), 60),
            group: None,
        }
    }

    /// Text the interactive filter searches over.
    pub fn haystack(&self) -> String {
        format!("{} {}", self.name, self.detail).to_lowercase()
    }
}

/// Build the picker list: launch configurations first, then compounds, then
/// tasks, each in the order they appear in their file.
pub fn runnables(workspace: &Workspace) -> Vec<Runnable> {
    let mut items: Vec<Runnable> = workspace
        .launches
        .iter()
        .map(Runnable::from_launch)
        .collect();

    items.extend(workspace.compounds.iter().map(|compound| Runnable {
        name: compound.name.clone(),
        kind: Kind::Compound,
        detail: ellipsize(&compound.configurations.join(" + "), 60),
        group: None,
    }));

    items.extend(workspace.tasks.iter().map(Runnable::from_task));
    items
}

/// The outcome of looking up a name given on the command line.
#[derive(Debug, PartialEq, Eq)]
pub enum Match {
    /// Index into the list that was searched.
    One(usize),
    /// Several candidates matched equally well.
    Ambiguous(Vec<usize>),
    None,
}

/// Resolve a name typed by the user against the available entries.
///
/// Tries progressively looser rules — exact, case-insensitive, prefix,
/// substring — and only reports ambiguity within the tier that matched, so
/// `vscl build` still works when a longer `build-docs` exists.
pub fn find(items: &[Runnable], query: &str) -> Match {
    let needle = query.to_lowercase();

    type Tier<'a> = Box<dyn Fn(&Runnable) -> bool + 'a>;
    let tiers: [Tier; 4] = [
        Box::new(|item: &Runnable| item.name == query),
        Box::new(|item: &Runnable| item.name.to_lowercase() == needle),
        Box::new(|item: &Runnable| item.name.to_lowercase().starts_with(&needle)),
        Box::new(|item: &Runnable| item.name.to_lowercase().contains(&needle)),
    ];

    for matches_tier in tiers {
        let hits: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| matches_tier(item))
            .map(|(index, _)| index)
            .collect();
        match hits.len() {
            0 => continue,
            1 => return Match::One(hits[0]),
            _ => return Match::Ambiguous(hits),
        }
    }

    Match::None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Compound, ShellWord};

    fn task(label: &str) -> Task {
        Task {
            label: label.to_string(),
            task_type: "shell".to_string(),
            command: Some(ShellWord::plain("cargo")),
            args: vec![ShellWord::plain("build")],
            script: None,
            path: None,
            options: Default::default(),
            group: None,
            is_default_in_group: false,
            detail: None,
            depends_on: Vec::new(),
            depends_in_sequence: false,
            is_background: false,
        }
    }

    fn launch(name: &str) -> Launch {
        Launch {
            name: name.to_string(),
            launch_type: "node".to_string(),
            request: "launch".to_string(),
            program: Some("${workspaceFolder}/src/app.js".to_string()),
            module: None,
            args: Vec::new(),
            cwd: None,
            env: Default::default(),
            runtime_executable: None,
            runtime_args: Vec::new(),
            pre_launch_task: None,
            post_debug_task: None,
        }
    }

    fn named(names: &[&str]) -> Vec<Runnable> {
        names
            .iter()
            .map(|n| Runnable::from_task(&task(n)))
            .collect()
    }

    #[test]
    fn summarises_a_task_as_its_command_line() {
        let runnable = Runnable::from_task(&task("build"));
        assert_eq!(runnable.name, "build");
        assert_eq!(runnable.kind, Kind::Task);
        assert_eq!(runnable.detail, "cargo build");
    }

    #[test]
    fn prefers_an_explicit_task_detail() {
        let mut task = task("build");
        task.detail = Some("Compile everything".to_string());
        assert_eq!(Runnable::from_task(&task).detail, "Compile everything");
    }

    #[test]
    fn summarises_an_npm_task_as_a_script_run() {
        let mut task = task("npm: dev");
        task.command = None;
        task.script = Some("dev".to_string());
        assert_eq!(Runnable::from_task(&task).detail, "npm run dev");
    }

    #[test]
    fn summarises_a_dependency_only_task_by_its_dependencies() {
        let mut task = task("all");
        task.command = None;
        task.depends_on = vec!["build".to_string(), "test".to_string()];
        assert_eq!(Runnable::from_task(&task).detail, "build, test");
    }

    #[test]
    fn summarises_a_launch_config_as_type_and_program() {
        let runnable = Runnable::from_launch(&launch("Launch app"));
        assert_eq!(runnable.kind, Kind::Launch);
        assert_eq!(runnable.detail, "node · src/app.js");
    }

    #[test]
    fn shortens_the_workspace_folder_variable_for_display() {
        let mut launch = launch("a");
        launch.program = Some("${workspaceFolder}".to_string());
        assert_eq!(Runnable::from_launch(&launch).detail, "node · .");
    }

    #[test]
    fn falls_back_to_module_then_runtime_executable() {
        let mut launch = launch("a");
        launch.program = None;
        launch.module = Some("pytest".to_string());
        assert_eq!(Runnable::from_launch(&launch).detail, "node · pytest");

        launch.module = None;
        launch.runtime_executable = Some("npx".to_string());
        assert_eq!(Runnable::from_launch(&launch).detail, "node · npx");

        launch.runtime_executable = None;
        assert_eq!(Runnable::from_launch(&launch).detail, "node");
    }

    #[test]
    fn truncates_a_very_long_detail() {
        let mut task = task("a");
        task.detail = Some("x".repeat(200));
        let detail = Runnable::from_task(&task).detail;
        assert_eq!(detail.chars().count(), 60);
        assert!(detail.ends_with('…'));
    }

    #[test]
    fn lists_launches_then_compounds_then_tasks() {
        let workspace = Workspace {
            root: "/repo".into(),
            tasks: vec![task("build")],
            launches: vec![launch("Run")],
            compounds: vec![Compound {
                name: "Both".to_string(),
                configurations: vec!["Run".to_string(), "Other".to_string()],
                pre_launch_task: None,
            }],
            sources: Vec::new(),
        };
        let items = runnables(&workspace);
        let names: Vec<_> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["Run", "Both", "build"]);
        assert_eq!(items[1].kind, Kind::Compound);
        assert_eq!(items[1].detail, "Run + Other");
    }

    #[test]
    fn finds_an_exact_name() {
        assert_eq!(find(&named(&["build", "test"]), "test"), Match::One(1));
    }

    #[test]
    fn finds_a_name_ignoring_case() {
        assert_eq!(find(&named(&["Build App"]), "build app"), Match::One(0));
    }

    #[test]
    fn finds_a_name_by_prefix() {
        assert_eq!(find(&named(&["build", "test"]), "bu"), Match::One(0));
    }

    #[test]
    fn finds_a_name_by_substring() {
        assert_eq!(find(&named(&["run integration"]), "integ"), Match::One(0));
    }

    #[test]
    fn prefers_an_exact_match_over_a_longer_prefix_match() {
        // Typing "build" should not be ambiguous just because "build-docs" exists.
        assert_eq!(
            find(&named(&["build", "build-docs"]), "build"),
            Match::One(0)
        );
    }

    #[test]
    fn prefers_a_prefix_match_over_a_substring_match() {
        assert_eq!(
            find(&named(&["test-all", "run-test"]), "test"),
            Match::One(0)
        );
    }

    #[test]
    fn reports_ambiguity_within_a_tier() {
        assert_eq!(
            find(&named(&["build-app", "build-docs"]), "build"),
            Match::Ambiguous(vec![0, 1])
        );
    }

    #[test]
    fn reports_no_match() {
        assert_eq!(find(&named(&["build"]), "deploy"), Match::None);
    }

    #[test]
    fn reports_no_match_against_an_empty_list() {
        assert_eq!(find(&[], "anything"), Match::None);
    }

    #[test]
    fn searches_name_and_detail_in_the_haystack() {
        let runnable = Runnable::from_task(&task("Build App"));
        assert_eq!(runnable.haystack(), "build app cargo build");
    }
}
