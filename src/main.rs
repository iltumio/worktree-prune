mod config;
mod prune;
mod targets;
mod tui;

use anyhow::{Result, bail};
use clap::Parser;
use prune::Mode;
use std::{io::IsTerminal, path::PathBuf};

#[derive(Parser, Debug, Clone)]
#[command(version, about)]
pub struct Args {
    #[arg(skip)]
    mode: Mode,
    /// Worktree names or paths (no arguments opens the TUI)
    worktrees: Vec<PathBuf>,
    /// Preview without removing anything (default)
    #[arg(short = 'n', long, overrides_with = "yes")]
    dry_run: bool,
    /// Apply the removal plan
    #[arg(short = 'y', long, overrides_with = "dry_run")]
    yes: bool,
    /// Discard local changes and allow local-only commits or stale files
    #[arg(short, long)]
    force: bool,
    /// Use sudo to remove foreign-owned or unwritable paths
    #[arg(short = 's', long)]
    sudo: bool,
    /// Hook mode: concise output and successful exit even on runtime errors
    #[arg(short, long)]
    quiet: bool,
    /// Leave Cargo target directories untouched
    #[arg(long, conflicts_with = "orphans")]
    keep_target: bool,
    /// Also delete the local branch
    #[arg(long)]
    delete_branch: bool,
    /// List worktrees and target sizes
    #[arg(long)]
    list: bool,
    /// Rank Cargo targets by size and show their worktrees (read-only)
    #[arg(long, conflicts_with_all = ["worktrees", "yes", "list", "stale", "orphans", "clean_targets", "delete_branch", "keep_target", "force", "sudo"])]
    targets: bool,
    /// Rank by exclusive extents using btrfs filesystem du
    #[arg(long, requires = "targets")]
    btrfs: bool,
    /// Clean only the named worktrees' Cargo targets, keeping checkouts and branches
    #[arg(long, requires = "worktrees", conflicts_with_all = ["force", "keep_target", "delete_branch", "stale", "orphans"])]
    clean_targets: bool,
    /// Select unregistered leftover directories
    #[arg(long)]
    stale: bool,
    /// Select unclaimed Cargo target directories
    #[arg(long)]
    orphans: bool,
    /// Recursively search this directory for Git repositories
    #[arg(short = 'C', long, default_value = ".")]
    repo: PathBuf,
}

fn run(args: &Args, interactive: bool) -> Result<()> {
    config::init()?;
    let repo = prune::Workspace::discover(&args.repo)?;
    let mut entries = repo.inventory(args.orphans || args.targets)?;
    if args.targets {
        return targets::report(&entries, args.btrfs, args.quiet);
    }
    if interactive {
        if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
            bail!("interactive mode requires a terminal; use --list for text output");
        }
        let mut interactive_args = args.clone();
        interactive_args.yes = true;
        while let Some(selected) = tui::select(&repo, &entries, &interactive_args)? {
            let apply = selected.args;
            let fresh = repo.inventory(args.orphans)?;
            let plan = repo.plan(&fresh, &apply)?;
            if plan.errors.is_empty() && plan.items != selected.plan.items {
                bail!("removal plan changed after confirmation; review a new plan");
            }
            repo.execute(&plan, &apply)?;
            if selected.plan.errors.is_empty() {
                break;
            }
            interactive_args.mode = match apply.mode {
                Mode::Clean => Mode::Clean,
                Mode::Remove | Mode::Unregister => Mode::Remove,
            };
            interactive_args.worktrees.clear();
            for error in selected.plan.errors {
                eprintln!("Deferred: {}", error.message);
                interactive_args.worktrees.push(error.path);
            }
            entries = repo.inventory(args.orphans)?;
        }
        return Ok(());
    }
    if args.list || (args.worktrees.is_empty() && !args.stale && !args.orphans) {
        repo.list(&entries, args.quiet);
    }
    if args.worktrees.is_empty() && !args.stale && !args.orphans {
        return Ok(());
    }
    let plan = repo.plan(&entries, args)?;
    if !args.quiet {
        println!("{}", plan.describe());
    }
    repo.execute(&plan, args)
}

fn main() {
    let interactive = std::env::args_os().len() == 1;
    let mut args = Args::parse();
    if args.clean_targets {
        args.mode = Mode::Clean;
    }
    if let Err(error) = run(&args, interactive)
        && !args.quiet
    {
        eprintln!("worktree-prune: {error:#}");
        std::process::exit(1);
    }
}
