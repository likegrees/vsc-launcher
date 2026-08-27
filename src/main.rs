use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{bail, Context, Result};
use clap::Parser;

use vscl::config::Workspace;
use vscl::model::{self, Kind, Match, Runnable};
use vscl::runner::{self, Planner, Stage};
use vscl::ui;
use vscl::vars::Vars;

/// Exit code shells use for "interrupted", which is what cancelling is.
const EXIT_CANCELLED: u8 = 130;

#[derive(Parser, Debug)]
#[command(
    name = "vscl",
    version,
    about = "Run VS Code launch configurations and tasks from the terminal",
    long_about = "Reads .vscode/launch.json and .vscode/tasks.json from the current \
repository and runs what they describe.\n\nWith no arguments it shows a list to pick \
from; give a name to run that entry straight away."
)]
struct Cli {
    /// Name of the task or launch configuration to run.
    ///
    /// Matched exactly first, then ignoring case, then by prefix or substring.
    name: Option<String>,

    /// List everything that can be run, then exit.
    #[arg(short, long)]
    list: bool,

    /// Print the commands that would run, without running them.
    #[arg(short = 'n', long)]
    dry_run: bool,

    /// Start looking for the .vscode directory here.
    #[arg(short = 'C', long, value_name = "DIR")]
    cwd: Option<PathBuf>,

    /// Only consider entries from tasks.json.
    #[arg(short, long, conflicts_with = "launch")]
    tasks: bool,

    /// Only consider entries from launch.json.
    #[arg(short = 'L', long)]
    launch: bool,
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("vscl: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<u8> {
    let cli = Cli::parse();

    let start = match &cli.cwd {
        Some(dir) => dir
            .canonicalize()
            .with_context(|| format!("reading {}", dir.display()))?,
        None => std::env::current_dir().context("reading the current directory")?,
    };

    let Some(workspace) = Workspace::discover(&start)? else {
        bail!(
            "no .vscode/tasks.json or .vscode/launch.json found in {} or any parent directory",
            start.display()
        );
    };

    let mut items = model::runnables(&workspace);
    if cli.tasks {
        items.retain(|item| item.kind == Kind::Task);
    } else if cli.launch {
        items.retain(|item| matches!(item.kind, Kind::Launch | Kind::Compound));
    }

    if items.is_empty() {
        let where_from = workspace
            .sources
            .iter()
            .map(|p| {
                p.strip_prefix(&workspace.root)
                    .unwrap_or(p)
                    .display()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join(" and ");
        bail!("{where_from} declares nothing that can be run");
    }

    if cli.list {
        print_list(&items);
        return Ok(0);
    }

    let chosen = match &cli.name {
        Some(name) => match model::find(&items, name) {
            Match::One(index) => items[index].clone(),
            Match::Ambiguous(candidates) => {
                let names: Vec<_> = candidates.iter().map(|i| items[*i].name.as_str()).collect();
                bail!("'{name}' matches several entries: {}", names.join(", "));
            }
            Match::None => {
                bail!(
                    "no task or launch configuration matches '{name}'\n\
                     run `vscl --list` to see what is available"
                );
            }
        },
        None => match ui::choose(items)? {
            Some(chosen) => chosen,
            None => return Ok(EXIT_CANCELLED),
        },
    };

    let planner = Planner::new(&workspace, Vars::new(&workspace.root));
    let plan = planner
        .plan(&chosen.name)
        .with_context(|| format!("preparing '{}'", chosen.name))?;

    if cli.dry_run {
        for step in plan.steps() {
            println!("# {} (in {})", step.label, step.cwd.display());
            println!("{}", step.command_line());
        }
        return Ok(0);
    }

    let code = runner::execute(&plan, announce)?;
    Ok(u8::try_from(code).unwrap_or(1))
}

/// Print a line before each stage so it is clear what is running.
fn announce(stage: &Stage) {
    let colour = std::env::var_os("NO_COLOR").is_none() && std::io::stderr().is_terminal();
    for step in &stage.steps {
        let line = format!("▸ {} · {}", step.label, step.display_line());
        if colour {
            eprintln!("\x1b[2m{line}\x1b[0m");
        } else {
            eprintln!("{line}");
        }
    }
}

fn print_list(items: &[Runnable]) {
    let width = items
        .iter()
        .map(|item| item.name.chars().count())
        .max()
        .unwrap_or(0);
    for item in items {
        let padding = " ".repeat(width - item.name.chars().count());
        println!(
            "{}{padding}  {:<8}  {}",
            item.name,
            item.kind.tag(),
            item.detail
        );
    }
}
