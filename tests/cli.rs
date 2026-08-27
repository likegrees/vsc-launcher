//! End-to-end tests: these run the real `vscl` binary against real `.vscode`
//! directories and, where it matters, let it actually spawn processes.

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;
use tempfile::TempDir;

/// A throwaway workspace with the given `.vscode` files.
struct Fixture {
    dir: TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            dir: TempDir::new().unwrap(),
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn tasks(self, json: &str) -> Self {
        self.write(".vscode/tasks.json", json)
    }

    fn launch(self, json: &str) -> Self {
        self.write(".vscode/launch.json", json)
    }

    fn write(self, relative: &str, contents: &str) -> Self {
        let path = self.dir.path().join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
        self
    }

    fn read(&self, relative: &str) -> String {
        fs::read_to_string(self.dir.path().join(relative)).unwrap_or_default()
    }

    /// `vscl` invoked with this workspace as its starting directory.
    fn vscl(&self) -> Command {
        let mut command = Command::cargo_bin("vscl").unwrap();
        command.current_dir(self.dir.path()).env("NO_COLOR", "1");
        command
    }
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

#[test]
fn reports_when_there_is_no_vscode_directory() {
    let fixture = Fixture::new();
    fixture
        .vscl()
        .arg("--list")
        .assert()
        .failure()
        .stderr(contains(
            "no .vscode/tasks.json or .vscode/launch.json found",
        ));
}

#[test]
fn finds_the_workspace_from_a_nested_directory() {
    let fixture = Fixture::new().tasks(r#"{"tasks": [{"label": "build", "command": "true"}]}"#);
    let nested = fixture.path().join("crates/api/src");
    fs::create_dir_all(&nested).unwrap();

    let mut command = Command::cargo_bin("vscl").unwrap();
    command
        .current_dir(&nested)
        .env("NO_COLOR", "1")
        .arg("--list")
        .assert()
        .success()
        .stdout(contains("build"));
}

#[test]
fn honours_an_explicit_start_directory() {
    let fixture = Fixture::new().tasks(r#"{"tasks": [{"label": "build", "command": "true"}]}"#);
    let elsewhere = TempDir::new().unwrap();

    let mut command = Command::cargo_bin("vscl").unwrap();
    command
        .current_dir(elsewhere.path())
        .env("NO_COLOR", "1")
        .args(["-C", fixture.path().to_str().unwrap(), "--list"])
        .assert()
        .success()
        .stdout(contains("build"));
}

#[test]
fn reports_a_workspace_that_declares_nothing() {
    Fixture::new()
        .tasks(r#"{"version": "2.0.0", "tasks": []}"#)
        .vscl()
        .arg("--list")
        .assert()
        .failure()
        .stderr(contains("declares nothing that can be run"));
}

#[test]
fn reports_the_file_that_could_not_be_parsed() {
    Fixture::new()
        .tasks("{ this is not json }")
        .vscl()
        .arg("--list")
        .assert()
        .failure()
        .stderr(contains("tasks.json"));
}

// ---------------------------------------------------------------------------
// Listing
// ---------------------------------------------------------------------------

#[test]
fn lists_tasks_and_launch_configurations_together() {
    Fixture::new()
        .tasks(
            r#"{
              // a comment, because VS Code allows them
              "version": "2.0.0",
              "tasks": [
                {"label": "build", "type": "shell", "command": "cargo", "args": ["build"]},
              ],
            }"#,
        )
        .launch(
            r#"{
              "configurations": [
                {"name": "Launch app", "type": "node", "program": "${workspaceFolder}/app.js"}
              ]
            }"#,
        )
        .vscl()
        .arg("--list")
        .assert()
        .success()
        .stdout(contains("Launch app").and(contains("launch")))
        .stdout(contains("build").and(contains("cargo build")));
}

#[test]
fn limits_the_list_to_tasks_or_to_launch_configurations() {
    let fixture = Fixture::new()
        .tasks(r#"{"tasks": [{"label": "build", "command": "true"}]}"#)
        .launch(r#"{"configurations": [{"name": "Run", "type": "node", "program": "a.js"}]}"#);

    fixture
        .vscl()
        .args(["--list", "--tasks"])
        .assert()
        .success()
        .stdout(contains("build").and(contains("Run").not()));

    fixture
        .vscl()
        .args(["--list", "--launch"])
        .assert()
        .success()
        .stdout(contains("Run").and(contains("build").not()));
}

// ---------------------------------------------------------------------------
// Running by name
// ---------------------------------------------------------------------------

#[test]
fn runs_a_task_named_on_the_command_line() {
    Fixture::new()
        .tasks(
            r#"{"tasks": [
                {"label": "greet", "type": "shell", "command": "echo", "args": ["hello there"]}
            ]}"#,
        )
        .vscl()
        .arg("greet")
        .assert()
        .success()
        .stdout(contains("hello there"));
}

#[test]
fn runs_a_process_task_without_a_shell() {
    // Metacharacters must reach the program literally, not the shell.
    Fixture::new()
        .tasks(
            r#"{"tasks": [
                {"label": "literal", "type": "process", "command": "echo", "args": ["a;b|c"]}
            ]}"#,
        )
        .vscl()
        .arg("literal")
        .assert()
        .success()
        .stdout(contains("a;b|c"));
}

#[test]
fn runs_a_shell_pipeline_given_as_a_single_command() {
    Fixture::new()
        .tasks(
            r#"{"tasks": [
                {"label": "piped", "type": "shell", "command": "echo one two | tr ' ' '-'"}
            ]}"#,
        )
        .vscl()
        .arg("piped")
        .assert()
        .success()
        .stdout(contains("one-two"));
}

#[test]
fn matches_a_name_by_prefix() {
    Fixture::new()
        .tasks(r#"{"tasks": [{"label": "integration", "type": "shell", "command": "echo ran"}]}"#)
        .vscl()
        .arg("integ")
        .assert()
        .success()
        .stdout(contains("ran"));
}

#[test]
fn matches_a_name_ignoring_case() {
    Fixture::new()
        .tasks(r#"{"tasks": [{"label": "Build App", "type": "shell", "command": "echo ran"}]}"#)
        .vscl()
        .arg("build app")
        .assert()
        .success()
        .stdout(contains("ran"));
}

#[test]
fn refuses_an_ambiguous_name_and_names_the_candidates() {
    Fixture::new()
        .tasks(
            r#"{"tasks": [
                {"label": "build-api", "command": "true"},
                {"label": "build-web", "command": "true"}
            ]}"#,
        )
        .vscl()
        .arg("build")
        .assert()
        .failure()
        .stderr(contains("matches several"))
        .stderr(contains("build-api").and(contains("build-web")));
}

#[test]
fn reports_a_name_that_matches_nothing() {
    Fixture::new()
        .tasks(r#"{"tasks": [{"label": "build", "command": "true"}]}"#)
        .vscl()
        .arg("deploy")
        .assert()
        .failure()
        .stderr(contains("no task or launch configuration matches 'deploy'"))
        .stderr(contains("--list"));
}

// ---------------------------------------------------------------------------
// Exit codes and failures
// ---------------------------------------------------------------------------

#[test]
fn passes_through_the_exit_code_of_the_command() {
    Fixture::new()
        .tasks(r#"{"tasks": [{"label": "fail", "type": "shell", "command": "exit 3"}]}"#)
        .vscl()
        .arg("fail")
        .assert()
        .code(3);
}

#[test]
fn stops_at_the_first_failing_dependency() {
    let fixture = Fixture::new().tasks(
        r#"{"tasks": [
            {"label": "boom", "type": "shell", "command": "exit 1"},
            {"label": "after", "type": "shell", "command": "echo should-not-run > marker.txt"},
            {"label": "both", "dependsOn": ["boom", "after"], "dependsOrder": "sequence"}
        ]}"#,
    );

    fixture.vscl().arg("both").assert().code(1);
    assert_eq!(fixture.read("marker.txt"), "", "later steps must not run");
}

#[test]
fn reports_a_program_that_is_not_installed() {
    Fixture::new()
        .tasks(
            r#"{"tasks": [
                {"label": "missing", "type": "process", "command": "definitely-not-a-real-binary"}
            ]}"#,
        )
        .vscl()
        .arg("missing")
        .assert()
        .failure()
        .stderr(contains("not on your PATH"));
}

#[test]
fn reports_a_dependency_cycle() {
    Fixture::new()
        .tasks(
            r#"{"tasks": [
                {"label": "a", "command": "true", "dependsOn": "b"},
                {"label": "b", "command": "true", "dependsOn": "a"}
            ]}"#,
        )
        .vscl()
        .arg("a")
        .assert()
        .failure()
        .stderr(contains("cycle"));
}

// ---------------------------------------------------------------------------
// Variables, options and ordering
// ---------------------------------------------------------------------------

#[test]
fn expands_the_workspace_folder_variable() {
    let fixture = Fixture::new().tasks(
        r#"{"tasks": [
            {"label": "where", "type": "shell", "command": "echo", "args": ["${workspaceFolder}"]}
        ]}"#,
    );
    let root = fixture.path().canonicalize().unwrap();

    fixture
        .vscl()
        .arg("where")
        .assert()
        .success()
        .stdout(contains(root.to_str().unwrap()));
}

#[test]
fn runs_in_the_configured_working_directory() {
    let fixture = Fixture::new().write("sub/marker", "x").tasks(
        r#"{"tasks": [
                {"label": "here", "type": "shell", "command": "ls",
                 "options": {"cwd": "${workspaceFolder}/sub"}}
            ]}"#,
    );

    fixture
        .vscl()
        .arg("here")
        .assert()
        .success()
        .stdout(contains("marker"));
}

#[test]
fn passes_the_configured_environment_to_the_command() {
    Fixture::new()
        .tasks(
            r#"{"tasks": [
                {"label": "env", "type": "shell", "command": "echo $GREETING",
                 "options": {"env": {"GREETING": "from-vscl"}}}
            ]}"#,
        )
        .vscl()
        .arg("env")
        .assert()
        .success()
        .stdout(contains("from-vscl"));
}

#[test]
fn runs_dependencies_in_order_before_the_task() {
    let fixture = Fixture::new().tasks(
        r#"{"tasks": [
            {"label": "one", "type": "shell", "command": "printf one >> order.txt"},
            {"label": "two", "type": "shell", "command": "printf two >> order.txt"},
            {"label": "last", "type": "shell", "command": "printf last >> order.txt",
             "dependsOn": ["one", "two"], "dependsOrder": "sequence"}
        ]}"#,
    );

    fixture.vscl().arg("last").assert().success();
    assert_eq!(fixture.read("order.txt"), "onetwolast");
}

#[test]
fn runs_parallel_dependencies_before_moving_on() {
    let fixture = Fixture::new().tasks(
        r#"{"tasks": [
            {"label": "a", "type": "shell", "command": "printf a >> done.txt"},
            {"label": "b", "type": "shell", "command": "printf b >> done.txt"},
            {"label": "all", "dependsOn": ["a", "b"]}
        ]}"#,
    );

    fixture.vscl().arg("all").assert().success();
    // The order between the two is not guaranteed, but both must have finished.
    let mut done: Vec<char> = fixture.read("done.txt").chars().collect();
    done.sort_unstable();
    assert_eq!(done, vec!['a', 'b']);
}

#[test]
fn applies_the_platform_override_for_this_machine() {
    let platform = if cfg!(target_os = "macos") {
        "osx"
    } else {
        "linux"
    };
    Fixture::new()
        .tasks(&format!(
            r#"{{"tasks": [{{
                "label": "p", "type": "shell", "command": "echo generic",
                "{platform}": {{"command": "echo specific"}}
            }}]}}"#
        ))
        .vscl()
        .arg("p")
        .assert()
        .success()
        .stdout(contains("specific"));
}

// ---------------------------------------------------------------------------
// Launch configurations
// ---------------------------------------------------------------------------

#[test]
fn runs_a_launch_configuration_program_directly() {
    Fixture::new()
        .launch(
            r#"{"configurations": [
                {"name": "Say hi", "type": "lldb", "request": "launch",
                 "program": "/bin/echo", "args": ["launched"]}
            ]}"#,
        )
        .vscl()
        .arg("Say hi")
        .assert()
        .success()
        .stdout(contains("launched"));
}

#[test]
fn runs_a_pre_launch_task_before_the_configuration() {
    let fixture = Fixture::new()
        .tasks(
            r#"{"tasks": [
                {"label": "prepare", "type": "shell", "command": "printf prepared >> log.txt"}
            ]}"#,
        )
        .launch(
            r#"{"configurations": [
                {"name": "Run", "type": "lldb", "program": "/bin/echo", "args": ["ran"],
                 "preLaunchTask": "prepare"}
            ]}"#,
        );

    fixture
        .vscl()
        .arg("Run")
        .assert()
        .success()
        .stdout(contains("ran"));
    assert_eq!(fixture.read("log.txt"), "prepared");
}

#[test]
fn refuses_an_attach_configuration() {
    Fixture::new()
        .launch(r#"{"configurations": [{"name": "Attach", "type": "node", "request": "attach"}]}"#)
        .vscl()
        .arg("Attach")
        .assert()
        .failure()
        .stderr(contains("attach"));
}

// ---------------------------------------------------------------------------
// Dry run and non-interactive use
// ---------------------------------------------------------------------------

#[test]
fn dry_run_prints_the_command_without_running_it() {
    let fixture = Fixture::new().tasks(
        r#"{"tasks": [
            {"label": "touchy", "type": "shell", "command": "touch side-effect.txt"}
        ]}"#,
    );

    fixture
        .vscl()
        .args(["--dry-run", "touchy"])
        .assert()
        .success()
        .stdout(contains("touch side-effect.txt"));

    assert!(
        !fixture.path().join("side-effect.txt").exists(),
        "--dry-run must not run anything"
    );
}

#[test]
fn dry_run_shows_every_step_of_a_dependency_chain() {
    Fixture::new()
        .tasks(
            r#"{"tasks": [
                {"label": "one", "type": "shell", "command": "echo one"},
                {"label": "two", "type": "shell", "command": "echo two", "dependsOn": "one"}
            ]}"#,
        )
        .vscl()
        .args(["--dry-run", "two"])
        .assert()
        .success()
        .stdout(contains("echo one").and(contains("echo two")));
}

#[test]
fn explains_that_the_picker_needs_a_terminal() {
    // stdin is not a terminal under the test harness, so the picker cannot run.
    Fixture::new()
        .tasks(r#"{"tasks": [{"label": "build", "command": "true"}]}"#)
        .vscl()
        .assert()
        .failure()
        .stderr(contains("not running in a terminal"));
}

#[test]
fn prints_help_and_version() {
    let fixture = Fixture::new();
    fixture
        .vscl()
        .arg("--help")
        .assert()
        .success()
        .stdout(contains("launch").and(contains("--list")));
    fixture
        .vscl()
        .arg("--version")
        .assert()
        .success()
        .stdout(contains(env!("CARGO_PKG_VERSION")));
}
