# vscl

Run your VS Code launch configurations and tasks from the terminal.

## Why

I mainly use Emacs, and I work in a team that only uses VS Code. The team's run
and build setup lives in `.vscode`, so I found it handy to have a tool that runs
it without opening the editor.

## What it does

If a repository has a `.vscode/launch.json` or `.vscode/tasks.json`, `vscl` reads it
and runs what it describes — no editor needed.

```
$ vscl
↑↓ move · type to filter · ⏎ run · esc cancel   1/7
❯
▸ Launch API             launch    node · src/api.js
  Launch Worker          launch    node · src/worker.js
  Everything             compound  Launch API + Launch Worker
  build                  task      cargo build
  test                   task      cargo test
  lint                   task      cargo clippy
  run integration tests  task      ./scripts/it.sh
```

Arrow keys to move, type to filter, <kbd>Enter</kbd> to run. Or skip the list entirely:

```bash
vscl build
```

## Install

```bash
cargo install --path .
```

## Usage

```
vscl [OPTIONS] [NAME]
```

| | |
|---|---|
| `NAME` | Task or configuration to run. Matched exactly first, then ignoring case, then by prefix, then by substring — so `vscl integ` finds `run integration tests`. |
| `-l`, `--list` | List everything that can be run, then exit. |
| `-n`, `--dry-run` | Print the commands that would run, without running them. |
| `-C`, `--cwd <DIR>` | Start looking for `.vscode` here instead of the current directory. |
| `-t`, `--tasks` | Only consider entries from `tasks.json`. |
| `-L`, `--launch` | Only consider entries from `launch.json`. |

`vscl` searches the current directory and its parents for the nearest `.vscode`
directory, so it works from anywhere inside a repository.

The exit code is the exit code of the command that ran; cancelling the picker
exits with 130.

## Running it in repositories you don't trust

`vscl` runs whatever the `.vscode` files say, including anything pulled in by
`dependsOn` or `preLaunchTask`. It has no equivalent of VS Code's Workspace Trust
prompt. In a repository you don't trust, look first:

```bash
vscl --dry-run build
```

## What it supports

**`tasks.json`** — `shell`, `process` and `npm` tasks; `args` with VS Code's
`escape` / `strong` / `weak` quoting; `options.cwd`, `options.env` and
`options.shell`; `group`; `dependsOn` with `dependsOrder` (`parallel`
dependencies really do run in parallel); `osx` / `linux` / `windows` platform
overrides; and the older `taskName` spelling.

A `type: shell` task whose `command` has no `args` is passed to the shell
untouched, so pipelines and `&&` chains written directly in `command` keep
working.

**`launch.json`** — `node`, `python` / `debugpy` (including `module`), `go`, and
the native debug types (`lldb`, `codelldb`, `cppdbg`, `gdb`), whose `program` is
run directly. `runtimeExecutable` and `runtimeArgs` override the interpreter.
`preLaunchTask` and `postDebugTask` run around the configuration, and
`compounds` run their configurations side by side.

Both files may contain comments and trailing commas, as VS Code allows.

**Variables** — `${workspaceFolder}`, `${workspaceFolderBasename}`,
`${workspaceRoot}`, `${cwd}`, `${userHome}`, `${pathSeparator}` and `${env:NAME}`
are expanded. Unknown variables are left alone.

## What it does not support

`vscl` runs things; it is not a debugger. These are reported as clear errors
rather than being half-run:

- `request: attach` configurations — there is nothing to start.
- Browser debug types (`chrome`, `msedge`, `firefox`) — only VS Code can drive those.
- Editor-context variables (`${file}`, `${lineNumber}`, `${selectedText}`, …) —
  they have no value outside an open editor.
- `${input:...}` and `${command:...}` — VS Code resolves these itself.

Problem matchers, background-task watching and task presentation options are
read but ignored: output goes straight to your terminal.

## Development

```bash
cargo test
```

The code is built test-first and split so that nearly all of it is testable
without a terminal or a subprocess: `jsonc` normalises VS Code's relaxed JSON,
`vars` expands `${...}`, `config` parses the two file formats, `model` builds the
list and resolves names, `runner` turns an entry into commands (planning is
separate from execution, which is what `--dry-run` prints), and `picker` is the
list's state machine with `ui` doing only the drawing.

## License

MIT — see [LICENSE](LICENSE).
