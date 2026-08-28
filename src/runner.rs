//! Turning a task or launch configuration into commands, and running them.
//!
//! Planning is kept separate from execution so the whole translation — shell
//! quoting, variable expansion, dependency ordering — can be tested without
//! spawning anything, and so `--dry-run` can show exactly what would run.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, bail, Context, Result};

use crate::config::{Launch, Quoting, ShellWord, Task, Workspace};
use crate::vars::Vars;

/// One process to spawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// The task or configuration this came from.
    pub label: String,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// Variables layered on top of the inherited environment.
    pub env: BTreeMap<String, String>,
}

impl Step {
    /// Render the step the way you would type it into a shell.
    pub fn command_line(&self) -> String {
        let mut parts: Vec<String> = self
            .env
            .iter()
            .map(|(k, v)| format!("{k}={}", quote_escape(v)))
            .collect();
        parts.push(quote_escape(&self.program));
        parts.extend(self.args.iter().map(|a| quote_escape(a)));
        parts.join(" ")
    }

    /// A human-friendly one-liner for the banner printed before the step runs.
    ///
    /// `sh -c "..."` is shown as the line the shell will run, since quoting the
    /// quoting makes the common case unreadable. Use [`Step::command_line`]
    /// when the output has to be exact.
    pub fn display_line(&self) -> String {
        let mut prefix: Vec<String> = self
            .env
            .iter()
            .map(|(k, v)| format!("{k}={}", quote_escape(v)))
            .collect();

        let body = match self.shell_script() {
            Some(script) => script.to_string(),
            None => {
                let mut parts = vec![quote_escape(&self.program)];
                parts.extend(self.args.iter().map(|a| quote_escape(a)));
                parts.join(" ")
            }
        };

        prefix.push(body);
        prefix.join(" ")
    }

    /// The script of a `<shell> -c <script>` invocation, if this is one.
    fn shell_script(&self) -> Option<&str> {
        let (script, flags) = self.args.split_last()?;
        // Every leading argument must be a flag, and one of them must be `-c`.
        if flags.is_empty() || !flags.iter().all(|flag| flag.starts_with('-')) {
            return None;
        }
        flags
            .iter()
            .any(|flag| flag.starts_with('-') && flag.contains('c'))
            .then_some(script.as_str())
    }
}

/// Steps that run together. Dependencies declared with the default
/// `dependsOrder` of `parallel` are spawned at the same time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage {
    pub parallel: bool,
    pub steps: Vec<Step>,
}

impl Stage {
    fn single(step: Step) -> Self {
        Self {
            parallel: false,
            steps: vec![step],
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub stages: Vec<Stage>,
}

impl Plan {
    pub fn steps(&self) -> impl Iterator<Item = &Step> {
        self.stages.iter().flat_map(|stage| stage.steps.iter())
    }

    pub fn is_empty(&self) -> bool {
        self.stages.iter().all(|stage| stage.steps.is_empty())
    }
}

// ---------------------------------------------------------------------------
// Shell quoting
// ---------------------------------------------------------------------------

/// Characters that make a word unsafe to hand to a shell unquoted.
fn needs_quoting(word: &str) -> bool {
    word.is_empty()
        || word
            .chars()
            .any(|c| !(c.is_alphanumeric() || "@%+=:,./-_".contains(c)))
}

fn quote_strong(word: &str) -> String {
    format!("'{}'", word.replace('\'', r#"'\''"#))
}

/// Double quotes: the shell still expands `$` inside, which is what VS Code's
/// `weak` quoting is for.
fn quote_weak(word: &str) -> String {
    let escaped = word
        .replace('\\', r"\\")
        .replace('"', r#"\""#)
        .replace('`', r"\`");
    format!("\"{escaped}\"")
}

/// Quote only when the word would otherwise be re-interpreted.
fn quote_escape(word: &str) -> String {
    if needs_quoting(word) {
        quote_strong(word)
    } else {
        word.to_string()
    }
}

fn quote(word: &str, quoting: Quoting) -> String {
    match quoting {
        Quoting::Strong => quote_strong(word),
        Quoting::Weak => quote_weak(word),
        Quoting::Escape => quote_escape(word),
    }
}

// ---------------------------------------------------------------------------
// Planning
// ---------------------------------------------------------------------------

pub struct Planner<'a> {
    workspace: &'a Workspace,
    vars: Vars,
    shell: String,
    shell_args: Vec<String>,
}

impl<'a> Planner<'a> {
    pub fn new(workspace: &'a Workspace, vars: Vars) -> Self {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
        Self {
            workspace,
            vars,
            shell,
            shell_args: vec!["-c".to_string()],
        }
    }

    /// Override the shell used for `type: shell` tasks — used by tests.
    pub fn with_shell(mut self, shell: impl Into<String>, args: &[&str]) -> Self {
        self.shell = shell.into();
        self.shell_args = args.iter().map(|a| a.to_string()).collect();
        self
    }

    fn expand(&self, text: &str) -> Result<String> {
        self.vars.substitute(text).map_err(|unresolved| {
            let details = unresolved
                .iter()
                .map(|u| u.to_string())
                .collect::<Vec<_>>()
                .join("\n  ");
            anyhow!("cannot expand a variable:\n  {details}")
        })
    }

    fn expand_all(&self, items: &[String]) -> Result<Vec<String>> {
        items.iter().map(|i| self.expand(i)).collect()
    }

    fn resolve_cwd(&self, cwd: Option<&str>) -> Result<PathBuf> {
        match cwd {
            Some(raw) => {
                let expanded = self.expand(raw)?;
                let path = PathBuf::from(expanded);
                Ok(if path.is_absolute() {
                    path
                } else {
                    self.workspace.root.join(path)
                })
            }
            None => Ok(self.workspace.root.clone()),
        }
    }

    /// Expand a field that names the program to run.
    ///
    /// VS Code expands an unset `${env:...}` to an empty string, which is right
    /// inside an argument and useless as a program name: it would reach the OS
    /// as an empty path and come back as `'' is not on your PATH`, saying
    /// nothing about which field emptied out. Name the field and its text
    /// instead.
    fn expand_program(&self, raw: &str, field: &str, launch_name: &str) -> Result<String> {
        let expanded = self.expand(raw)?;
        if expanded.is_empty() {
            bail!("'{launch_name}' has {field} '{raw}', which expanded to nothing");
        }
        Ok(expanded)
    }

    fn expand_env(&self, env: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>> {
        env.iter()
            .map(|(k, v)| Ok((k.clone(), self.expand(v)?)))
            .collect()
    }

    /// Build the full plan for a name, including everything it depends on.
    pub fn plan(&self, name: &str) -> Result<Plan> {
        let mut plan = Plan::default();
        let mut trail = Vec::new();
        self.plan_into(name, &mut plan, &mut trail)?;
        if plan.is_empty() {
            bail!("'{name}' has nothing to run");
        }
        Ok(plan)
    }

    fn plan_into(&self, name: &str, plan: &mut Plan, trail: &mut Vec<String>) -> Result<()> {
        if trail.iter().any(|seen| seen == name) {
            trail.push(name.to_string());
            bail!("dependency cycle: {}", trail.join(" → "));
        }
        trail.push(name.to_string());

        if let Some(task) = self.workspace.task(name) {
            self.plan_task(task, plan, trail)?;
        } else if let Some(launch) = self.workspace.launch(name) {
            self.plan_launch(launch, plan, trail)?;
        } else if let Some(compound) = self.workspace.compound(name) {
            if let Some(pre) = &compound.pre_launch_task {
                self.plan_into(pre, plan, trail)?;
            }
            let mut steps = Vec::new();
            for config in &compound.configurations {
                let launch = self.workspace.launch(config).ok_or_else(|| {
                    anyhow!("compound '{name}' refers to unknown configuration '{config}'")
                })?;
                steps.push(self.launch_step(launch)?);
            }
            // A compound exists precisely to run its parts side by side.
            plan.stages.push(Stage {
                parallel: true,
                steps,
            });
        } else {
            bail!("no task or launch configuration named '{name}'");
        }

        trail.pop();
        Ok(())
    }

    fn plan_task(&self, task: &Task, plan: &mut Plan, trail: &mut Vec<String>) -> Result<()> {
        if !task.depends_on.is_empty() {
            let mut dependency_plans = Vec::new();
            for dependency in &task.depends_on {
                let mut sub = Plan::default();
                self.plan_into(dependency, &mut sub, trail)?;
                dependency_plans.push(sub);
            }

            let each_is_one_step = dependency_plans
                .iter()
                .all(|p| p.stages.len() == 1 && p.stages[0].steps.len() == 1);

            if !task.depends_in_sequence && dependency_plans.len() > 1 && each_is_one_step {
                plan.stages.push(Stage {
                    parallel: true,
                    steps: dependency_plans
                        .into_iter()
                        .map(|p| p.stages.into_iter().next().unwrap().steps.pop_first_step())
                        .collect(),
                });
            } else {
                for sub in dependency_plans {
                    plan.stages.extend(sub.stages);
                }
            }
        }

        // A task may exist only to group its dependencies.
        if task.command.is_some() || task.script.is_some() {
            plan.stages.push(Stage::single(self.task_step(task)?));
        } else if task.depends_on.is_empty() {
            bail!("task '{}' has no command to run", task.label);
        }
        Ok(())
    }

    fn plan_launch(&self, launch: &Launch, plan: &mut Plan, trail: &mut Vec<String>) -> Result<()> {
        if let Some(pre) = &launch.pre_launch_task {
            self.plan_into(pre, plan, trail)?;
        }
        plan.stages.push(Stage::single(self.launch_step(launch)?));
        if let Some(post) = &launch.post_debug_task {
            self.plan_into(post, plan, trail)?;
        }
        Ok(())
    }

    fn task_step(&self, task: &Task) -> Result<Step> {
        // A detected task carries the folder it was found in as `path`, which
        // is where its manifest lives and so where it has to run. An explicit
        // `options.cwd` is the more specific answer and still wins.
        let cwd = self.resolve_cwd(task.options.cwd.as_deref().or(task.path.as_deref()))?;
        let env = self.expand_env(&task.options.env)?;

        let (program, args) = match task.task_type.as_str() {
            "npm" => {
                let script = task
                    .script
                    .as_deref()
                    .ok_or_else(|| anyhow!("npm task '{}' has no script", task.label))?;
                let mut args = if script == "install" {
                    vec!["install".to_string()]
                } else {
                    vec!["run".to_string(), self.expand(script)?]
                };
                for arg in &task.args {
                    args.push(self.expand(&arg.value)?);
                }
                ("npm".to_string(), args)
            }
            // rust-analyzer's `cargo` tasks put the subcommand in `command`, so
            // it names an argument to cargo rather than a program of its own.
            "cargo" => {
                let subcommand = task
                    .command
                    .as_ref()
                    .ok_or_else(|| anyhow!("cargo task '{}' has no command", task.label))?;
                let mut args = vec![self.expand(&subcommand.value)?];
                for arg in &task.args {
                    args.push(self.expand(&arg.value)?);
                }
                ("cargo".to_string(), args)
            }
            "shell" => {
                let command = task
                    .command
                    .as_ref()
                    .ok_or_else(|| anyhow!("shell task '{}' has no command", task.label))?;
                let line = self.shell_line(command, &task.args)?;
                let shell = task
                    .options
                    .shell_executable
                    .clone()
                    .unwrap_or_else(|| self.shell.clone());
                let mut args = if task.options.shell_executable.is_some()
                    && !task.options.shell_args.is_empty()
                {
                    task.options.shell_args.clone()
                } else {
                    self.shell_args.clone()
                };
                args.push(line);
                (self.expand(&shell)?, args)
            }
            // `process` and anything we do not specifically understand are run
            // directly, which is right for `process` and the best guess
            // otherwise.
            _ => {
                let command = task.command.as_ref().ok_or_else(|| {
                    anyhow!(
                        "task '{}' has type '{}', which needs a command to run outside VS Code",
                        task.label,
                        task.task_type
                    )
                })?;
                let program = self.expand(&command.value)?;
                let mut args = Vec::new();
                for arg in &task.args {
                    args.push(self.expand(&arg.value)?);
                }
                (program, args)
            }
        };

        Ok(Step {
            label: task.label.clone(),
            program,
            args,
            cwd,
            env,
        })
    }

    /// Build the single string handed to `sh -c`.
    ///
    /// With no arguments the command is passed through untouched, so task files
    /// that put a whole pipeline in `command` keep working.
    fn shell_line(&self, command: &ShellWord, args: &[ShellWord]) -> Result<String> {
        if args.is_empty() {
            return self.expand(&command.value);
        }
        let mut line = quote(&self.expand(&command.value)?, command.quoting);
        for arg in args {
            line.push(' ');
            line.push_str(&quote(&self.expand(&arg.value)?, arg.quoting));
        }
        Ok(line)
    }

    fn launch_step(&self, launch: &Launch) -> Result<Step> {
        if launch.request == "attach" {
            bail!(
                "'{}' is an attach configuration — it needs a running debugger, so there is nothing to start",
                launch.name
            );
        }

        // Checked before the runtime, which would otherwise hide it: a browser
        // configuration needs VS Code's adapter to drive the browser, and that
        // stays true when it names a `runtimeExecutable` of its own.
        if matches!(
            launch.launch_type.as_str(),
            "chrome" | "msedge" | "firefox" | "pwa-chrome" | "pwa-msedge"
        ) {
            bail!(
                "'{}' is a {} browser-debug configuration, which only VS Code can start",
                launch.name,
                launch.launch_type
            );
        }

        let cwd = self.resolve_cwd(launch.cwd.as_deref())?;
        let env = self.expand_env(&launch.env)?;
        let program = launch
            .program
            .as_deref()
            .map(|p| self.expand_program(p, "program", &launch.name))
            .transpose()?;
        let args = self.expand_all(&launch.args)?;
        let runtime_args = self.expand_all(&launch.runtime_args)?;

        let (executable, mut leading) = match &launch.runtime_executable {
            // An explicit runtime replaces whatever the type would have chosen.
            Some(runtime) => (
                self.expand_program(runtime, "runtimeExecutable", &launch.name)?,
                runtime_args,
            ),
            None => match launch.launch_type.as_str() {
                "node" | "pwa-node" | "node-terminal" => ("node".to_string(), runtime_args),
                "python" | "debugpy" => {
                    let mut leading = runtime_args;
                    if let Some(module) = &launch.module {
                        leading.push("-m".to_string());
                        leading.push(self.expand(module)?);
                    }
                    ("python3".to_string(), leading)
                }
                "go" => ("go".to_string(), vec!["run".to_string()]),
                // Native debuggers point `program` at an executable we can run.
                "lldb" | "codelldb" | "cppdbg" | "cppvsdbg" | "gdb" => {
                    let program = program
                        .clone()
                        .ok_or_else(|| anyhow!("'{}' has no program to run", launch.name))?;
                    return Ok(Step {
                        label: launch.name.clone(),
                        program,
                        args,
                        cwd,
                        env,
                    });
                }
                other => {
                    // Unknown type but a concrete program: run it directly.
                    let program = program.clone().ok_or_else(|| {
                        anyhow!(
                            "'{}' has debug type '{}' and no program, so there is nothing to run outside VS Code",
                            launch.name,
                            if other.is_empty() { "unset" } else { other }
                        )
                    })?;
                    return Ok(Step {
                        label: launch.name.clone(),
                        program,
                        args,
                        cwd,
                        env,
                    });
                }
            },
        };

        // Python's `-m` form takes the module instead of a script path.
        let skip_program =
            launch.module.is_some() && matches!(launch.launch_type.as_str(), "python" | "debugpy");
        if !skip_program {
            if let Some(program) = program {
                leading.push(program);
            }
        }
        leading.extend(args);

        Ok(Step {
            label: launch.name.clone(),
            program: executable,
            args: leading,
            cwd,
            env,
        })
    }
}

/// Small helper so `plan_task` can move a single step out of a stage.
trait PopFirstStep {
    fn pop_first_step(self) -> Step;
}

impl PopFirstStep for Vec<Step> {
    fn pop_first_step(mut self) -> Step {
        self.remove(0)
    }
}

// ---------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------

fn spawn(step: &Step) -> Result<std::process::Child> {
    let mut command = Command::new(&step.program);
    command.args(&step.args).current_dir(&step.cwd);
    for (key, value) in &step.env {
        command.env(key, value);
    }
    command.spawn().with_context(|| {
        if which(&step.program).is_none() {
            format!("'{}' is not on your PATH", step.program)
        } else {
            format!("starting '{}'", step.program)
        }
    })
}

/// Look up a bare program name on `PATH`, so a missing tool gets a clear message.
fn which(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        let path = Path::new(program);
        return path.is_file().then(|| path.to_path_buf());
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(program))
            .find(|candidate| candidate.is_file())
    })
}

/// Run every stage in order, stopping at the first failure.
///
/// Returns the exit code to hand back to the caller's shell.
pub fn execute(plan: &Plan, announce: impl Fn(&Stage)) -> Result<i32> {
    for stage in &plan.stages {
        announce(stage);

        if stage.parallel && stage.steps.len() > 1 {
            let mut children = Vec::new();
            for step in &stage.steps {
                children.push((step, spawn(step)?));
            }
            let mut failure = 0;
            for (step, mut child) in children {
                let status = child
                    .wait()
                    .with_context(|| format!("waiting for '{}'", step.label))?;
                if !status.success() && failure == 0 {
                    failure = status.code().unwrap_or(1);
                }
            }
            if failure != 0 {
                return Ok(failure);
            }
        } else {
            for step in &stage.steps {
                let status = spawn(step)?
                    .wait()
                    .with_context(|| format!("waiting for '{}'", step.label))?;
                if !status.success() {
                    return Ok(status.code().unwrap_or(1));
                }
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Compound, Options};

    fn workspace() -> Workspace {
        Workspace {
            root: PathBuf::from("/repo"),
            ..Default::default()
        }
    }

    fn planner(workspace: &Workspace) -> Planner<'_> {
        let vars = Vars::with_env(
            &workspace.root,
            &workspace.root,
            Some(PathBuf::from("/home/tester")),
            BTreeMap::new(),
        );
        Planner::new(workspace, vars).with_shell("/bin/sh", &["-c"])
    }

    fn task(label: &str) -> Task {
        Task {
            label: label.to_string(),
            task_type: "process".to_string(),
            command: Some(ShellWord::plain("echo")),
            args: vec![ShellWord::plain("hi")],
            script: None,
            path: None,
            options: Options::default(),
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
            program: Some("${workspaceFolder}/app.js".to_string()),
            module: None,
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            runtime_executable: None,
            runtime_args: Vec::new(),
            pre_launch_task: None,
            post_debug_task: None,
        }
    }

    fn plan_of(workspace: &Workspace, name: &str) -> Plan {
        planner(workspace).plan(name).expect("should plan")
    }

    fn only_step(workspace: &Workspace, name: &str) -> Step {
        let plan = plan_of(workspace, name);
        let steps: Vec<_> = plan.steps().cloned().collect();
        assert_eq!(steps.len(), 1, "expected exactly one step");
        steps.into_iter().next().unwrap()
    }

    // -- quoting ----------------------------------------------------------

    #[test]
    fn leaves_safe_words_unquoted() {
        assert_eq!(quote_escape("cargo"), "cargo");
        assert_eq!(quote_escape("--release"), "--release");
        assert_eq!(quote_escape("src/main.rs"), "src/main.rs");
    }

    #[test]
    fn quotes_words_containing_spaces_or_metacharacters() {
        assert_eq!(quote_escape("a b"), "'a b'");
        assert_eq!(quote_escape("a;b"), "'a;b'");
        assert_eq!(quote_escape("$HOME"), "'$HOME'");
        assert_eq!(quote_escape(""), "''");
    }

    #[test]
    fn quotes_embedded_single_quotes_safely() {
        assert_eq!(quote_escape("it's"), r#"'it'\''s'"#);
    }

    #[test]
    fn strong_quoting_always_wraps() {
        assert_eq!(quote("cargo", Quoting::Strong), "'cargo'");
    }

    #[test]
    fn weak_quoting_leaves_expansion_intact() {
        assert_eq!(quote("$HOME/x", Quoting::Weak), r#""$HOME/x""#);
        assert_eq!(quote(r#"say "hi""#, Quoting::Weak), r#""say \"hi\"""#);
    }

    // -- tasks ------------------------------------------------------------

    #[test]
    fn plans_a_process_task_as_a_direct_command() {
        let mut workspace = workspace();
        workspace.tasks.push(task("build"));
        let step = only_step(&workspace, "build");
        assert_eq!(step.program, "echo");
        assert_eq!(step.args, vec!["hi"]);
        assert_eq!(step.cwd, PathBuf::from("/repo"));
    }

    #[test]
    fn plans_a_shell_task_through_the_shell() {
        let mut workspace = workspace();
        let mut task = task("build");
        task.task_type = "shell".to_string();
        task.command = Some(ShellWord::plain("cargo"));
        task.args = vec![ShellWord::plain("build"), ShellWord::plain("--release")];
        workspace.tasks.push(task);

        let step = only_step(&workspace, "build");
        assert_eq!(step.program, "/bin/sh");
        assert_eq!(step.args, vec!["-c", "cargo build --release"]);
    }

    #[test]
    fn passes_a_bare_shell_command_through_untouched() {
        // A whole pipeline in `command` must keep working.
        let mut workspace = workspace();
        let mut task = task("chain");
        task.task_type = "shell".to_string();
        task.command = Some(ShellWord::plain("cargo build && cargo test | tee out.log"));
        task.args = Vec::new();
        workspace.tasks.push(task);

        let step = only_step(&workspace, "chain");
        assert_eq!(
            step.args,
            vec!["-c", "cargo build && cargo test | tee out.log"]
        );
    }

    #[test]
    fn quotes_shell_task_arguments_that_need_it() {
        let mut workspace = workspace();
        let mut task = task("say");
        task.task_type = "shell".to_string();
        task.command = Some(ShellWord::plain("echo"));
        task.args = vec![ShellWord::plain("hello world")];
        workspace.tasks.push(task);

        assert_eq!(only_step(&workspace, "say").args[1], "echo 'hello world'");
    }

    #[test]
    fn honours_an_explicit_shell_from_task_options() {
        let mut workspace = workspace();
        let mut task = task("z");
        task.task_type = "shell".to_string();
        task.options.shell_executable = Some("/bin/zsh".to_string());
        task.options.shell_args = vec!["-lc".to_string()];
        workspace.tasks.push(task);

        let step = only_step(&workspace, "z");
        assert_eq!(step.program, "/bin/zsh");
        assert_eq!(step.args[0], "-lc");
    }

    #[test]
    fn plans_an_npm_task_as_npm_run() {
        let mut workspace = workspace();
        let mut task = task("npm: dev");
        task.task_type = "npm".to_string();
        task.command = None;
        task.args = Vec::new();
        task.script = Some("dev".to_string());
        workspace.tasks.push(task);

        let step = only_step(&workspace, "npm: dev");
        assert_eq!(step.program, "npm");
        assert_eq!(step.args, vec!["run", "dev"]);
    }

    #[test]
    fn plans_npm_install_without_the_run_verb() {
        let mut workspace = workspace();
        let mut task = task("npm: install");
        task.task_type = "npm".to_string();
        task.command = None;
        task.args = Vec::new();
        task.script = Some("install".to_string());
        workspace.tasks.push(task);

        assert_eq!(only_step(&workspace, "npm: install").args, vec!["install"]);
    }

    #[test]
    fn runs_a_detected_task_in_the_folder_it_was_found_in() {
        let mut workspace = workspace();
        let mut task = task("npm: dev");
        task.task_type = "npm".to_string();
        task.command = None;
        task.args = Vec::new();
        task.script = Some("dev".to_string());
        task.path = Some("frontend".to_string());
        workspace.tasks.push(task);

        assert_eq!(
            only_step(&workspace, "npm: dev").cwd,
            PathBuf::from("/repo/frontend")
        );
    }

    #[test]
    fn an_explicit_cwd_wins_over_the_folder_of_a_detected_task() {
        let mut workspace = workspace();
        let mut task = task("npm: dev");
        task.task_type = "npm".to_string();
        task.command = None;
        task.args = Vec::new();
        task.script = Some("dev".to_string());
        task.path = Some("frontend".to_string());
        task.options.cwd = Some("${workspaceFolder}/elsewhere".to_string());
        workspace.tasks.push(task);

        assert_eq!(
            only_step(&workspace, "npm: dev").cwd,
            PathBuf::from("/repo/elsewhere")
        );
    }

    #[test]
    fn plans_a_cargo_task_with_the_command_as_a_subcommand() {
        let mut workspace = workspace();
        let mut task = task("build debug");
        task.task_type = "cargo".to_string();
        task.command = Some(ShellWord::plain("build"));
        task.args = vec![ShellWord::plain("--locked")];
        workspace.tasks.push(task);

        let step = only_step(&workspace, "build debug");
        assert_eq!(step.program, "cargo");
        assert_eq!(step.args, vec!["build", "--locked"]);
    }

    #[test]
    fn expands_variables_in_a_cargo_task() {
        let mut workspace = workspace();
        let mut task = task("build");
        task.task_type = "cargo".to_string();
        task.command = Some(ShellWord::plain("build"));
        task.args = vec![ShellWord::plain("--manifest-path=${workspaceFolder}/Cargo.toml")];
        workspace.tasks.push(task);

        assert_eq!(
            only_step(&workspace, "build").args,
            vec!["build", "--manifest-path=/repo/Cargo.toml"]
        );
    }

    #[test]
    fn refuses_a_cargo_task_without_a_command() {
        let mut workspace = workspace();
        let mut task = task("nothing");
        task.task_type = "cargo".to_string();
        task.command = None;
        workspace.tasks.push(task);

        let err = format!("{}", planner(&workspace).plan("nothing").unwrap_err());
        assert!(err.contains("no command"), "got: {err}");
    }

    #[test]
    fn expands_variables_in_commands_cwd_and_env() {
        let mut workspace = workspace();
        let mut task = task("build");
        task.command = Some(ShellWord::plain("${workspaceFolder}/scripts/build.sh"));
        task.args = vec![ShellWord::plain("${workspaceFolderBasename}")];
        task.options.cwd = Some("${workspaceFolder}/sub".to_string());
        task.options
            .env
            .insert("ROOT".to_string(), "${workspaceFolder}".to_string());
        workspace.tasks.push(task);

        let step = only_step(&workspace, "build");
        assert_eq!(step.program, "/repo/scripts/build.sh");
        assert_eq!(step.args, vec!["repo"]);
        assert_eq!(step.cwd, PathBuf::from("/repo/sub"));
        assert_eq!(step.env.get("ROOT").unwrap(), "/repo");
    }

    #[test]
    fn resolves_a_relative_cwd_against_the_workspace_root() {
        let mut workspace = workspace();
        let mut task = task("a");
        task.options.cwd = Some("packages/api".to_string());
        workspace.tasks.push(task);
        assert_eq!(
            only_step(&workspace, "a").cwd,
            PathBuf::from("/repo/packages/api")
        );
    }

    #[test]
    fn refuses_a_command_using_an_editor_only_variable() {
        let mut workspace = workspace();
        let mut task = task("a");
        task.args = vec![ShellWord::plain("${file}")];
        workspace.tasks.push(task);

        let err = planner(&workspace).plan("a").unwrap_err();
        assert!(format!("{err}").contains("${file}"), "got: {err}");
    }

    // -- dependencies -----------------------------------------------------

    #[test]
    fn runs_a_single_dependency_before_the_task() {
        let mut workspace = workspace();
        let mut main = task("test");
        main.depends_on = vec!["build".to_string()];
        workspace.tasks.push(task("build"));
        workspace.tasks.push(main);

        let plan = plan_of(&workspace, "test");
        let labels: Vec<_> = plan.steps().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, vec!["build", "test"]);
    }

    #[test]
    fn runs_several_dependencies_in_parallel_by_default() {
        let mut workspace = workspace();
        let mut main = task("all");
        main.command = None;
        main.args = Vec::new();
        main.depends_on = vec!["a".to_string(), "b".to_string()];
        workspace.tasks.push(task("a"));
        workspace.tasks.push(task("b"));
        workspace.tasks.push(main);

        let plan = plan_of(&workspace, "all");
        assert_eq!(plan.stages.len(), 1);
        assert!(plan.stages[0].parallel);
        assert_eq!(plan.stages[0].steps.len(), 2);
    }

    #[test]
    fn runs_dependencies_one_at_a_time_when_the_order_is_a_sequence() {
        let mut workspace = workspace();
        let mut main = task("all");
        main.command = None;
        main.args = Vec::new();
        main.depends_on = vec!["a".to_string(), "b".to_string()];
        main.depends_in_sequence = true;
        workspace.tasks.push(task("a"));
        workspace.tasks.push(task("b"));
        workspace.tasks.push(main);

        let plan = plan_of(&workspace, "all");
        assert_eq!(plan.stages.len(), 2);
        assert!(plan.stages.iter().all(|s| !s.parallel));
        let labels: Vec<_> = plan.steps().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, vec!["a", "b"]);
    }

    #[test]
    fn allows_a_task_that_only_groups_dependencies() {
        let mut workspace = workspace();
        let mut main = task("all");
        main.command = None;
        main.args = Vec::new();
        main.depends_on = vec!["a".to_string()];
        workspace.tasks.push(task("a"));
        workspace.tasks.push(main);

        let labels: Vec<_> = plan_of(&workspace, "all")
            .steps()
            .map(|s| s.label.to_string())
            .collect();
        assert_eq!(labels, vec!["a"]);
    }

    #[test]
    fn detects_a_dependency_cycle() {
        let mut workspace = workspace();
        let mut a = task("a");
        a.depends_on = vec!["b".to_string()];
        let mut b = task("b");
        b.depends_on = vec!["a".to_string()];
        workspace.tasks.push(a);
        workspace.tasks.push(b);

        let err = planner(&workspace).plan("a").unwrap_err();
        assert!(format!("{err}").contains("cycle"), "got: {err}");
    }

    #[test]
    fn reports_a_missing_dependency_by_name() {
        let mut workspace = workspace();
        let mut a = task("a");
        a.depends_on = vec!["ghost".to_string()];
        workspace.tasks.push(a);

        let err = planner(&workspace).plan("a").unwrap_err();
        assert!(format!("{err}").contains("ghost"), "got: {err}");
    }

    #[test]
    fn reports_an_unknown_name() {
        let err = planner(&workspace()).plan("nope").unwrap_err();
        assert!(format!("{err}").contains("nope"));
    }

    // -- launch configurations -------------------------------------------

    #[test]
    fn plans_a_node_launch_config() {
        let mut workspace = workspace();
        let mut config = launch("Run");
        config.args = vec!["--port".to_string(), "3000".to_string()];
        workspace.launches.push(config);

        let step = only_step(&workspace, "Run");
        assert_eq!(step.program, "node");
        assert_eq!(step.args, vec!["/repo/app.js", "--port", "3000"]);
    }

    #[test]
    fn a_runtime_executable_replaces_the_default_interpreter() {
        let mut workspace = workspace();
        let mut config = launch("Run");
        config.runtime_executable = Some("npx".to_string());
        config.runtime_args = vec!["tsx".to_string()];
        workspace.launches.push(config);

        let step = only_step(&workspace, "Run");
        assert_eq!(step.program, "npx");
        assert_eq!(step.args, vec!["tsx", "/repo/app.js"]);
    }

    #[test]
    fn plans_a_python_launch_config() {
        let mut workspace = workspace();
        let mut config = launch("Run");
        config.launch_type = "debugpy".to_string();
        config.program = Some("${workspaceFolder}/main.py".to_string());
        workspace.launches.push(config);

        let step = only_step(&workspace, "Run");
        assert_eq!(step.program, "python3");
        assert_eq!(step.args, vec!["/repo/main.py"]);
    }

    #[test]
    fn plans_a_python_module_launch_config() {
        let mut workspace = workspace();
        let mut config = launch("Run");
        config.launch_type = "python".to_string();
        config.program = None;
        config.module = Some("pytest".to_string());
        config.args = vec!["-q".to_string()];
        workspace.launches.push(config);

        let step = only_step(&workspace, "Run");
        assert_eq!(step.program, "python3");
        assert_eq!(step.args, vec!["-m", "pytest", "-q"]);
    }

    #[test]
    fn plans_a_go_launch_config() {
        let mut workspace = workspace();
        let mut config = launch("Run");
        config.launch_type = "go".to_string();
        config.program = Some("${workspaceFolder}/cmd/api".to_string());
        workspace.launches.push(config);

        let step = only_step(&workspace, "Run");
        assert_eq!(step.program, "go");
        assert_eq!(step.args, vec!["run", "/repo/cmd/api"]);
    }

    #[test]
    fn runs_a_native_debug_target_directly() {
        let mut workspace = workspace();
        let mut config = launch("Run");
        config.launch_type = "lldb".to_string();
        config.program = Some("${workspaceFolder}/target/debug/app".to_string());
        workspace.launches.push(config);

        let step = only_step(&workspace, "Run");
        assert_eq!(step.program, "/repo/target/debug/app");
        assert!(step.args.is_empty());
    }

    #[test]
    fn runs_an_unknown_debug_type_with_a_program_directly() {
        let mut workspace = workspace();
        let mut config = launch("Run");
        config.launch_type = "some-extension".to_string();
        config.program = Some("/usr/local/bin/thing".to_string());
        workspace.launches.push(config);

        assert_eq!(only_step(&workspace, "Run").program, "/usr/local/bin/thing");
    }

    #[test]
    fn refuses_an_attach_configuration() {
        let mut workspace = workspace();
        let mut config = launch("Attach");
        config.request = "attach".to_string();
        workspace.launches.push(config);

        let err = planner(&workspace).plan("Attach").unwrap_err();
        assert!(format!("{err}").contains("attach"), "got: {err}");
    }

    #[test]
    fn refuses_a_browser_debug_configuration() {
        let mut workspace = workspace();
        let mut config = launch("Web");
        config.launch_type = "chrome".to_string();
        workspace.launches.push(config);

        let err = planner(&workspace).plan("Web").unwrap_err();
        assert!(format!("{err}").contains("browser"), "got: {err}");
    }

    #[test]
    fn refuses_a_browser_debug_configuration_naming_its_own_runtime() {
        let mut workspace = workspace();
        let mut config = launch("Web");
        config.launch_type = "chrome".to_string();
        // Pointing at a specific browser build must not slip past the check.
        config.runtime_executable = Some("/Applications/Chromium.app".to_string());
        workspace.launches.push(config);

        let err = planner(&workspace).plan("Web").unwrap_err();
        assert!(format!("{err}").contains("browser"), "got: {err}");
    }

    #[test]
    fn refuses_a_runtime_executable_that_expands_to_nothing() {
        let mut workspace = workspace();
        let mut config = launch("Run");
        config.runtime_executable = Some("${env:NOT_SET}".to_string());
        workspace.launches.push(config);

        let err = format!("{}", planner(&workspace).plan("Run").unwrap_err());
        assert!(err.contains("runtimeExecutable"), "got: {err}");
        assert!(err.contains("${env:NOT_SET}"), "got: {err}");
    }

    #[test]
    fn refuses_a_program_that_expands_to_nothing() {
        let mut workspace = workspace();
        let mut config = launch("Run");
        config.launch_type = "lldb".to_string();
        config.program = Some("${env:NOT_SET}".to_string());
        workspace.launches.push(config);

        let err = format!("{}", planner(&workspace).plan("Run").unwrap_err());
        assert!(err.contains("program"), "got: {err}");
        assert!(err.contains("expanded to nothing"), "got: {err}");
    }

    #[test]
    fn runs_a_pre_launch_task_first() {
        let mut workspace = workspace();
        let mut config = launch("Run");
        config.pre_launch_task = Some("build".to_string());
        workspace.tasks.push(task("build"));
        workspace.launches.push(config);

        let labels: Vec<_> = plan_of(&workspace, "Run")
            .steps()
            .map(|s| s.label.to_string())
            .collect();
        assert_eq!(labels, vec!["build", "Run"]);
    }

    #[test]
    fn runs_a_post_debug_task_last() {
        let mut workspace = workspace();
        let mut config = launch("Run");
        config.post_debug_task = Some("clean".to_string());
        workspace.tasks.push(task("clean"));
        workspace.launches.push(config);

        let labels: Vec<_> = plan_of(&workspace, "Run")
            .steps()
            .map(|s| s.label.to_string())
            .collect();
        assert_eq!(labels, vec!["Run", "clean"]);
    }

    #[test]
    fn plans_a_compound_as_one_parallel_stage() {
        let mut workspace = workspace();
        workspace.launches.push(launch("Api"));
        workspace.launches.push(launch("Web"));
        workspace.compounds.push(Compound {
            name: "Both".to_string(),
            configurations: vec!["Api".to_string(), "Web".to_string()],
            pre_launch_task: None,
        });

        let plan = plan_of(&workspace, "Both");
        assert_eq!(plan.stages.len(), 1);
        assert!(plan.stages[0].parallel);
        assert_eq!(plan.stages[0].steps.len(), 2);
    }

    #[test]
    fn reports_a_compound_pointing_at_a_missing_configuration() {
        let mut workspace = workspace();
        workspace.compounds.push(Compound {
            name: "Both".to_string(),
            configurations: vec!["Ghost".to_string()],
            pre_launch_task: None,
        });

        let err = planner(&workspace).plan("Both").unwrap_err();
        assert!(format!("{err}").contains("Ghost"), "got: {err}");
    }

    #[test]
    fn renders_a_step_as_a_shell_command_line() {
        let step = Step {
            label: "a".to_string(),
            program: "echo".to_string(),
            args: vec!["hello world".to_string()],
            cwd: PathBuf::from("/repo"),
            env: BTreeMap::from([("K".to_string(), "v 1".to_string())]),
        };
        assert_eq!(step.command_line(), "K='v 1' echo 'hello world'");
    }

    #[test]
    fn announces_a_shell_step_as_the_line_the_shell_will_run() {
        // `/bin/zsh -c 'echo '\''hi there'\''' is accurate but unreadable.
        let step = Step {
            label: "a".to_string(),
            program: "/bin/zsh".to_string(),
            args: vec!["-c".to_string(), "echo 'hi there'".to_string()],
            cwd: PathBuf::from("/repo"),
            env: BTreeMap::new(),
        };
        assert_eq!(step.display_line(), "echo 'hi there'");
    }

    #[test]
    fn announces_a_shell_step_with_combined_flags() {
        let step = Step {
            label: "a".to_string(),
            program: "/bin/zsh".to_string(),
            args: vec!["-lc".to_string(), "cargo build".to_string()],
            cwd: PathBuf::from("/repo"),
            env: BTreeMap::new(),
        };
        assert_eq!(step.display_line(), "cargo build");
    }

    #[test]
    fn announces_a_direct_step_as_its_full_command_line() {
        let step = Step {
            label: "a".to_string(),
            program: "cargo".to_string(),
            args: vec!["build".to_string(), "--release".to_string()],
            cwd: PathBuf::from("/repo"),
            env: BTreeMap::new(),
        };
        assert_eq!(step.display_line(), "cargo build --release");
    }

    #[test]
    fn announces_environment_overrides_even_for_a_shell_step() {
        let step = Step {
            label: "a".to_string(),
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "make".to_string()],
            cwd: PathBuf::from("/repo"),
            env: BTreeMap::from([("CI".to_string(), "1".to_string())]),
        };
        assert_eq!(step.display_line(), "CI=1 make");
    }

    #[test]
    fn does_not_mistake_a_normal_argument_for_a_shell_line() {
        // `git -C /repo status` must not collapse to just "status".
        let step = Step {
            label: "a".to_string(),
            program: "git".to_string(),
            args: vec!["-C".to_string(), "/repo".to_string(), "status".to_string()],
            cwd: PathBuf::from("/repo"),
            env: BTreeMap::new(),
        };
        assert_eq!(step.display_line(), "git -C /repo status");
    }

    #[test]
    fn finds_an_absolute_program_only_when_it_exists() {
        assert!(which("/bin/sh").is_some());
        assert!(which("/definitely/not/here").is_none());
    }
}
