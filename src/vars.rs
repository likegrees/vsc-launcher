//! Expansion of the `${...}` variables VS Code allows inside `tasks.json` and
//! `launch.json`.
//!
//! Only the variables that still mean something outside an editor can be
//! resolved. Editor-context ones (`${file}`, `${lineNumber}`, ...) are reported
//! as errors rather than silently expanded to something wrong, and genuinely
//! unknown variables are left alone the way VS Code leaves them.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// Variables that only have a value while a file is open in the editor.
const EDITOR_ONLY: &[&str] = &[
    "file",
    "fileBasename",
    "fileBasenameNoExtension",
    "fileDirname",
    "fileDirnameBasename",
    "fileExtname",
    "fileWorkspaceFolder",
    "relativeFile",
    "relativeFileDirname",
    "lineNumber",
    "selectedText",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedVariable {
    pub name: String,
    pub reason: Reason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// Depends on the editor's open file or selection.
    EditorOnly,
    /// `${input:...}` / `${command:...}` — needs VS Code to run something.
    NeedsEditor,
}

impl fmt::Display for UnresolvedVariable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.reason {
            Reason::EditorOnly => write!(
                f,
                "${{{}}} refers to the file open in the editor, which has no meaning here",
                self.name
            ),
            Reason::NeedsEditor => write!(
                f,
                "${{{}}} is resolved by VS Code itself and is not supported",
                self.name
            ),
        }
    }
}

/// The values available for substitution.
#[derive(Debug, Clone)]
pub struct Vars {
    workspace_folder: PathBuf,
    cwd: PathBuf,
    home: Option<PathBuf>,
    env: BTreeMap<String, String>,
}

impl Vars {
    pub fn new(workspace_folder: impl Into<PathBuf>) -> Self {
        let workspace_folder = workspace_folder.into();
        Self {
            cwd: std::env::current_dir().unwrap_or_else(|_| workspace_folder.clone()),
            home: std::env::var_os("HOME").map(PathBuf::from),
            env: std::env::vars().collect(),
            workspace_folder,
        }
    }

    /// Build a `Vars` with an explicit environment — used by tests to stay
    /// independent of the machine they run on.
    pub fn with_env(
        workspace_folder: impl Into<PathBuf>,
        cwd: impl Into<PathBuf>,
        home: Option<PathBuf>,
        env: BTreeMap<String, String>,
    ) -> Self {
        Self {
            workspace_folder: workspace_folder.into(),
            cwd: cwd.into(),
            home,
            env,
        }
    }

    pub fn workspace_folder(&self) -> &Path {
        &self.workspace_folder
    }

    /// Expand every `${...}` occurrence in `input`.
    ///
    /// Returns every variable that could not be resolved, so the caller can
    /// report them all at once instead of one per run.
    pub fn substitute(&self, input: &str) -> Result<String, Vec<UnresolvedVariable>> {
        let mut out = String::with_capacity(input.len());
        let mut unresolved: Vec<UnresolvedVariable> = Vec::new();
        let mut rest = input;

        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let Some(end) = after.find('}') else {
                // Unterminated — treat the remainder as literal text.
                out.push_str(&rest[start..]);
                rest = "";
                break;
            };
            let name = &after[..end];
            match self.resolve(name) {
                Ok(value) => out.push_str(&value),
                Err(reason) => {
                    let unresolved_var = UnresolvedVariable {
                        name: name.to_string(),
                        reason,
                    };
                    if !unresolved.contains(&unresolved_var) {
                        unresolved.push(unresolved_var);
                    }
                }
            }
            rest = &after[end + 1..];
        }
        out.push_str(rest);

        if unresolved.is_empty() {
            Ok(out)
        } else {
            Err(unresolved)
        }
    }

    fn resolve(&self, name: &str) -> Result<String, Reason> {
        if let Some(var) = name.strip_prefix("env:") {
            // VS Code substitutes an empty string for a variable that is unset.
            return Ok(self.env.get(var).cloned().unwrap_or_default());
        }
        if name.starts_with("input:") || name.starts_with("command:") {
            return Err(Reason::NeedsEditor);
        }
        if EDITOR_ONLY.contains(&name) {
            return Err(Reason::EditorOnly);
        }

        Ok(match name {
            "workspaceFolder" | "workspaceRoot" => self.workspace_folder.display().to_string(),
            "workspaceFolderBasename" => self
                .workspace_folder
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            "cwd" => self.cwd.display().to_string(),
            "userHome" => self
                .home
                .as_ref()
                .map(|h| h.display().to_string())
                .unwrap_or_default(),
            "pathSeparator" | "/" => std::path::MAIN_SEPARATOR.to_string(),
            // Unknown variables are left verbatim, as VS Code does.
            other => format!("${{{other}}}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> Vars {
        let mut env = BTreeMap::new();
        env.insert("PROFILE".to_string(), "release".to_string());
        env.insert("EMPTY".to_string(), String::new());
        Vars::with_env(
            "/repo/my-app",
            "/repo/my-app/sub",
            Some(PathBuf::from("/Users/tester")),
            env,
        )
    }

    fn sub(input: &str) -> String {
        vars().substitute(input).expect("should resolve")
    }

    #[test]
    fn leaves_text_without_variables_untouched() {
        assert_eq!(sub("cargo build --release"), "cargo build --release");
    }

    #[test]
    fn expands_workspace_folder() {
        assert_eq!(sub("${workspaceFolder}/src"), "/repo/my-app/src");
    }

    #[test]
    fn expands_legacy_workspace_root_alias() {
        assert_eq!(sub("${workspaceRoot}"), "/repo/my-app");
    }

    #[test]
    fn expands_workspace_folder_basename() {
        assert_eq!(sub("${workspaceFolderBasename}"), "my-app");
    }

    #[test]
    fn expands_cwd_and_user_home() {
        assert_eq!(sub("${cwd}"), "/repo/my-app/sub");
        assert_eq!(sub("${userHome}"), "/Users/tester");
    }

    #[test]
    fn expands_path_separator() {
        assert_eq!(sub("a${pathSeparator}b"), "a/b");
        assert_eq!(sub("a${/}b"), "a/b");
    }

    #[test]
    fn expands_environment_variables() {
        assert_eq!(sub("target/${env:PROFILE}"), "target/release");
    }

    #[test]
    fn expands_unset_environment_variable_to_empty_string() {
        assert_eq!(sub("[${env:NOT_SET}]"), "[]");
        assert_eq!(sub("[${env:EMPTY}]"), "[]");
    }

    #[test]
    fn expands_several_variables_in_one_string() {
        assert_eq!(
            sub("${workspaceFolder}/target/${env:PROFILE}/${workspaceFolderBasename}"),
            "/repo/my-app/target/release/my-app"
        );
    }

    #[test]
    fn leaves_unknown_variables_verbatim() {
        assert_eq!(sub("${somethingElse}"), "${somethingElse}");
    }

    #[test]
    fn leaves_unterminated_variable_verbatim() {
        assert_eq!(sub("${workspaceFolder"), "${workspaceFolder");
    }

    #[test]
    fn rejects_editor_only_variables() {
        let err = vars().substitute("node ${file}").unwrap_err();
        assert_eq!(err.len(), 1);
        assert_eq!(err[0].name, "file");
        assert_eq!(err[0].reason, Reason::EditorOnly);
        assert!(err[0].to_string().contains("${file}"));
    }

    #[test]
    fn rejects_input_and_command_variables() {
        let err = vars()
            .substitute("${input:pickPort} ${command:x}")
            .unwrap_err();
        assert_eq!(err.len(), 2);
        assert!(err.iter().all(|u| u.reason == Reason::NeedsEditor));
    }

    #[test]
    fn reports_every_unresolved_variable_once() {
        let err = vars()
            .substitute("${file} ${lineNumber} ${file}")
            .unwrap_err();
        let names: Vec<_> = err.iter().map(|u| u.name.as_str()).collect();
        assert_eq!(names, vec!["file", "lineNumber"]);
    }

    #[test]
    fn handles_adjacent_variables() {
        assert_eq!(
            sub("${workspaceFolderBasename}${workspaceFolderBasename}"),
            "my-appmy-app"
        );
    }

    #[test]
    fn handles_empty_input() {
        assert_eq!(sub(""), "");
    }
}
