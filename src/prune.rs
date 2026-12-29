use crate::Args;
use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Component, Path, PathBuf},
    process::{Command, Output},
};
use walkdir::WalkDir;

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Main,
    Worktree,
    Stale,
    Orphan,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub repository: PathBuf,
    pub path: PathBuf,
    pub branch: Option<String>,
    pub target: PathBuf,
    // A missing checkout may have used the old basename convention.
    // Protect that path without ever selecting it for deletion by inference.
    legacy_target: Option<PathBuf>,
    pub kind: Kind,
    pub locked: bool,
    prunable: bool,
    pub head: Option<String>,
}
impl Entry {
    fn claims(&self, path: &Path) -> bool {
        overlaps(path, &self.target)
            || self
                .legacy_target
                .as_ref()
                .is_some_and(|p| overlaps(path, p))
    }

    pub fn can_unregister(&self) -> bool {
        self.kind == Kind::Worktree
            && self.prunable
            && !self.locked
            && fs::symlink_metadata(&self.path)
                .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
    }

    pub fn name(&self) -> String {
        self.path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }
}
pub struct Repo {
    root: PathBuf,
    common: PathBuf,
    main: PathBuf,
    base: PathBuf,
    key: PathBuf,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Mode {
    #[default]
    Remove,
    Clean,
    Unregister,
}

#[derive(Clone, PartialEq)]
pub struct Item {
    pub entry: Entry,
    pub target: bool,
    pub mode: Mode,
}
pub struct Blocker {
    pub path: PathBuf,
    pub message: String,
}

pub struct Plan {
    pub items: Vec<Item>,
    pub errors: Vec<Blocker>,
    pub notes: Vec<String>,
}
impl Plan {
    fn check_unblocked(&self, label: &str) -> Result<()> {
        ensure!(
            self.errors.is_empty(),
            "{label} blocked; nothing removed\n{}",
            self.errors
                .iter()
                .map(|e| e.message.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        );
        Ok(())
    }

    pub fn describe(&self) -> String {
        let mut lines = self.notes.clone();
        for item in &self.items {
            if item.mode == Mode::Unregister {
                lines.push(format!("UNREGISTER {}", item.entry.path.display()));
                continue;
            }
            if item.mode == Mode::Clean {
                lines.push(format!(
                    "CLEAN cargo target: {}",
                    item.entry.target.display()
                ));
                lines.push(format!("  KEEP worktree: {}", item.entry.path.display()));
                continue;
            }
            lines.push(format!(
                "REMOVE {:?}: {}",
                item.entry.kind,
                item.entry.path.display()
            ));
            if item.target {
                lines.push(format!("  cargo target: {}", item.entry.target.display()));
            }
        }
        lines.extend(
            self.errors
                .iter()
                .map(|e| format!("BLOCKED: {}", e.message)),
        );
        if lines.is_empty() {
            lines.push("Nothing to do.".into());
        }
        lines.join("\n")
    }
}
fn output(cmd: &mut Command) -> Result<Output> {
    let out = cmd
        .output()
        .with_context(|| format!("cannot run {cmd:?}"))?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(out)
}
fn text(cmd: &mut Command) -> Result<String> {
    Ok(String::from_utf8(output(cmd)?.stdout)?.trim().into())
}
// Resolve existing ancestors too, so missing paths and symlink aliases compare safely.
fn absolute(path: &Path) -> Result<PathBuf> {
    let full = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut out = PathBuf::new();
    for c in full.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => (),
            other => {
                out.push(other.as_os_str());
                if out.exists() {
                    out = fs::canonicalize(&out)?;
                } else if out.is_symlink() {
                    bail!("dangling symlink: {}", out.display());
                }
            }
        }
    }
    Ok(out)
}
fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}
impl Repo {
    pub fn open(path: &Path) -> Result<Self> {
        let root = absolute(path)?;
        let common = absolute(Path::new(&text(
            Command::new("git").arg("-C").arg(&root).args([
                "rev-parse",
                "--path-format=absolute",
                "--git-common-dir",
            ]),
        )?))?;
        let main = if common.file_name() == Some(OsStr::new(".git")) {
            common.parent().unwrap().to_owned()
        } else {
            common.clone()
        };
        let name = if common.file_name() == Some(OsStr::new(".git")) {
            main.file_name().unwrap()
        } else {
            common.file_stem().context("repository has no name")?
        };
        let base = absolute(
            &std::env::var_os("CARGO_TARGET_BASE_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/.cargo-targets/targets")),
        )?;
        let key = base.join(name);
        ensure!(
            base.parent().is_some(),
            "Cargo target base must not be the filesystem root"
        );
        Ok(Self {
            root,
            common,
            main,
            base,
            key,
        })
    }
    fn git(&self) -> Command {
        let mut c = Command::new("git");
        c.arg("-C").arg(&self.common);
        c
    }
    // cargo-target-provision uses Git's administrative ID, which survives
    // moves and disambiguates sibling checkouts with identical basenames.
    // Read the back-pointers so missing worktrees still claim their targets.
    fn worktree_ids(&self) -> Result<BTreeMap<PathBuf, OsString>> {
        let mut ids = BTreeMap::new();
        let admin = self.common.join("worktrees");
        if !admin.try_exists()? {
            return Ok(ids);
        }
        for dir in fs::read_dir(admin)? {
            let dir = dir?;
            if !dir.file_type()?.is_dir() {
                continue;
            }
            let file = dir.path().join("gitdir");
            let raw = fs::read(&file).with_context(|| format!("cannot read {}", file.display()))?;
            let pointer = OsStr::from_bytes(raw.strip_suffix(b"\n").unwrap_or(&raw));
            let path = dir.path().join(pointer);
            let wt = absolute(path.parent().context("invalid worktree gitdir")?)?;
            ensure!(
                ids.insert(wt.clone(), dir.file_name()).is_none(),
                "ambiguous Git registrations for {}",
                wt.display()
            );
        }
        Ok(ids)
    }
    fn registered(&self) -> Result<Vec<Entry>> {
        let raw = output(self.git().args(["worktree", "list", "--porcelain", "-z"]))?.stdout;
        let ids = self.worktree_ids()?;
        let mut result = Vec::new();
        let mut current: Option<Entry> = None;
        for field in raw.split(|b| *b == 0) {
            if let Some(path) = field.strip_prefix(b"worktree ") {
                if let Some(e) = current.take() {
                    result.push(e);
                }
                let path = absolute(Path::new(OsStr::from_bytes(path)))?;
                let kind = if path == self.main || path == self.common {
                    Kind::Main
                } else {
                    Kind::Worktree
                };
                let id = if kind == Kind::Worktree {
                    Some(
                        ids.get(&path)
                            .with_context(|| {
                                format!("cannot identify Git worktree {}", path.display())
                            })?
                            .as_os_str(),
                    )
                } else {
                    None
                };
                let legacy_target =
                    if id != path.file_name() && id.is_some() && !path.try_exists()? {
                        Some(self.target(&path, None)?)
                    } else {
                        None
                    };
                current = Some(Entry {
                    repository: self.common.clone(),
                    target: self.target(&path, id)?,
                    legacy_target,
                    path,
                    kind,
                    branch: None,
                    locked: false,
                    prunable: false,
                    head: None,
                });
            } else if let Some(e) = &mut current {
                if let Some(branch) = field.strip_prefix(b"branch refs/heads/") {
                    e.branch = Some(String::from_utf8(branch.to_vec())?);
                }
                if let Some(head) = field.strip_prefix(b"HEAD ") {
                    e.head = Some(String::from_utf8(head.to_vec())?);
                }
                if field == b"prunable" || field.starts_with(b"prunable ") {
                    e.prunable = true;
                }
                if field.starts_with(b"locked") {
                    e.locked = true;
                }
            }
        }
        if let Some(e) = current {
            result.push(e);
        }
        Ok(result)
    }
    fn target(&self, wt: &Path, id: Option<&OsStr>) -> Result<PathBuf> {
        // Cargo gives the extensionless spelling precedence when both exist.
        for cfg in [wt.join(".cargo/config"), wt.join(".cargo/config.toml")] {
            if cfg.exists() {
                let value: toml::Value = toml::from_str(&fs::read_to_string(&cfg)?)
                    .with_context(|| format!("invalid {}", cfg.display()))?;
                if let Some(td) = value.get("build").and_then(|b| b.get("target-dir")) {
                    let td = td.as_str().context("build.target-dir must be a string")?;
                    return absolute(&wt.join(td));
                }
                break;
            }
        }
        let external = absolute(
            &self
                .key
                .join(if wt == self.main {
                    OsStr::new("main")
                } else {
                    id.or_else(|| wt.file_name())
                        .context("worktree has no name")?
                })
                .join("target"),
        )?;
        let local = wt.join("target");
        if !external.exists() && local.is_dir() {
            absolute(&local)
        } else {
            Ok(external)
        }
    }

    pub fn inventory(&self, orphans: bool) -> Result<Vec<Entry>> {
        let mut entries = self.registered()?;
        let mut parents: BTreeSet<PathBuf> = entries
            .iter()
            .filter(|e| e.kind == Kind::Worktree)
            .filter_map(|e| e.path.parent().map(Path::to_owned))
            .collect();
        for p in [".claude/worktrees", ".worktrees", "worktrees"] {
            parents.insert(self.main.join(p));
        }
        for parent in parents {
            if !parent.is_dir() {
                continue;
            }
            for child in fs::read_dir(parent)? {
                let child = child?;
                if !child.file_type()?.is_dir() {
                    continue;
                }
                let path = absolute(&child.path())?;
                if entries
                    .iter()
                    .any(|e| overlaps(&e.path, &path) && e.kind != Kind::Main)
                    || path == self.main
                    || path == self.common
                {
                    continue;
                }
                let git = path.join(".git");
                let target = self.target(&path, None)?;
                let ours = if git.is_file() {
                    fs::read_to_string(&git)?
                        .trim()
                        .strip_prefix("gitdir: ")
                        .and_then(|s| absolute(&path.join(s)).ok())
                        .is_some_and(|p| p.starts_with(self.common.join("worktrees")))
                } else if git.exists() || git.is_symlink() {
                    false
                } else {
                    target.starts_with(&self.key)
                        && (target.is_dir()
                            || path.join(".cargo/config.toml").is_file()
                            || path.join(".cargo/config").is_file())
                };
                if ours {
                    entries.push(Entry {
                        repository: self.common.clone(),
                        path,
                        target,
                        branch: None,
                        kind: Kind::Stale,
                        legacy_target: None,
                        locked: false,
                        prunable: false,
                        head: None,
                    });
                }
            }
        }
        if orphans && self.key.is_dir() {
            for child in fs::read_dir(&self.key)? {
                let child = child?;
                if !child.file_type()?.is_dir() || child.file_name() == "main" {
                    continue;
                }
                let path = absolute(&child.path())?;
                if !path.starts_with(&self.key)
                    || entries
                        .iter()
                        .any(|e| e.claims(&path) || overlaps(&path, &e.path))
                {
                    continue;
                }
                entries.push(Entry {
                    repository: self.common.clone(),
                    target: path.clone(),
                    path,
                    branch: None,
                    kind: Kind::Orphan,
                    legacy_target: None,
                    locked: false,
                    prunable: false,
                    head: None,
                });
            }
        }
        Ok(entries)
    }
    pub fn state(&self, entry: &Entry) -> Result<String> {
        if entry.kind != Kind::Worktree {
            return Ok(format!("{:?}", entry.kind).to_lowercase());
        }
        if !entry.path.is_dir() {
            return Ok("missing".into());
        }
        let tip = text(
            Command::new("git")
                .arg("-C")
                .arg(&entry.path)
                .args(["rev-parse", "HEAD"]),
        )?;
        let refs = text(self.git().args([
            "for-each-ref",
            "--format=%(refname)",
            "--contains",
            &tip,
            "refs/remotes",
            "refs/heads/main",
            "refs/heads/master",
        ]))?;
        if refs.lines().any(|r| {
            r == "refs/heads/main"
                || r == "refs/heads/master"
                || r == "refs/remotes/origin/main"
                || r == "refs/remotes/origin/master"
                || r.starts_with("refs/remotes/origin/sprint-")
        }) {
            return Ok("merged".into());
        }
        if refs.lines().any(|r| r.starts_with("refs/remotes/")) {
            return Ok("pushed".into());
        }
        // An old merged PR for a reused branch does not prove its current tip is safe.
        // Only local reachability evidence is accepted; no forge/network dependency.
        Ok("local-only".into())
    }
    pub fn dirty(&self, entry: &Entry) -> Result<bool> {
        let status = output(Command::new("git").arg("-C").arg(&entry.path).args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
        ]))?;
        Ok(!status.stdout.is_empty())
    }
    pub fn list(&self, entries: &[Entry], quiet: bool) {
        if quiet {
            return;
        }
        println!(
            "{:<25} {:<28} {:<12} {:<7} TARGET",
            "NAME", "BRANCH", "STATE", "DIRTY"
        );
        let rows: Vec<_> = entries
            .par_iter()
            .map(|e| {
                let state = self.state(e).unwrap_or_else(|_| "unknown".into());
                let dirty = if e.kind == Kind::Worktree || e.kind == Kind::Main {
                    self.dirty(e)
                        .map(|d| if d { "yes" } else { "no" })
                        .unwrap_or("?")
                } else {
                    "?"
                };
                format!(
                    "{:<25} {:<28} {:<12} {:<7} {}  {}",
                    e.name().escape_default(),
                    e.branch.as_deref().unwrap_or("(detached)"),
                    state,
                    dirty,
                    human(bytes(&e.target)),
                    e.target.display()
                )
            })
            .collect();
        for row in rows {
            println!("{row}");
        }
    }
    fn target_safe(&self, entry: &Entry, entries: &[Entry]) -> bool {
        let td = &entry.target;
        td != &self.base
            && td != &self.key
            && td.starts_with(&self.base)
            && !overlaps(td, &self.key.join("main"))
            && !overlaps(td, &self.common)
            && !td.starts_with(&self.main)
            && !self.main.starts_with(td)
            && !entries
                .iter()
                .any(|e| e.path != entry.path && (e.claims(td) || overlaps(td, &e.path)))
            && (entry.kind == Kind::Orphan || !entry.path.starts_with(td))
    }
    fn clean_target_safe(&self, entry: &Entry, entries: &[Entry]) -> Result<()> {
        let td = &entry.target;
        ensure!(
            matches!(entry.kind, Kind::Main | Kind::Worktree),
            "only registered worktrees can be cleaned"
        );
        let local = entry.path.join("target");
        let local_target = td == &local && !local.is_symlink();
        ensure!(
            local_target || (td.starts_with(&self.base) && td != &self.base && td != &self.key),
            "target outside the Cargo target base or protected"
        );
        ensure!(
            !overlaps(td, &self.common)
                && !self.main.starts_with(td)
                && !entry.path.starts_with(td),
            "target overlaps repository files"
        );
        ensure!(
            !entries.iter().any(|other| other.path != entry.path
                && (other.claims(td)
                    || other.path.starts_with(td)
                    || (!local_target && td.starts_with(&other.path)))),
            "target is shared or overlaps another worktree"
        );
        if local_target {
            let tracked = output(
                Command::new("git")
                    .arg("-C")
                    .arg(&entry.path)
                    .args(["ls-files", "-z", "--", "target"]),
            )?;
            ensure!(
                tracked.stdout.is_empty(),
                "target contains tracked source files"
            );
        }
        ensure!(
            !absolute(&std::env::current_dir()?)?.starts_with(td),
            "target contains the current working directory"
        );
        Ok(())
    }
    pub fn plan(&self, entries: &[Entry], args: &Args) -> Result<Plan> {
        let mut plan = Plan {
            items: vec![],
            errors: vec![],
            notes: vec![],
        };
        let (selected, errors) = select_entries(entries, args)?;
        plan.errors.extend(errors);
        // Indexed collection keeps items and diagnostics in selection order.
        let selected: Vec<_> = selected.into_iter().collect();
        let parts: Vec<_> = selected.par_iter().map(|&i| {
            let mut plan = Plan { items: vec![], errors: vec![], notes: vec![] };
            let e = &entries[i];
            let blocked = |message| Blocker { path: e.path.clone(), message };
            if args.mode == Mode::Clean {
                let check = (|| -> Result<()> {
                    self.clean_target_safe(e, entries)?;
                    if e.target.exists() {
                        ensure!(e.target.is_dir(), "target is not a directory");
                        preflight(&e.target, args.sudo)?;
                    }
                    Ok(())
                })();
                if let Err(error) = check {
                    plan.errors
                        .push(blocked(format!("{}: {error:#}", e.target.display())));
                } else if e.target.is_dir() {
                    plan.items.push(Item {
                        entry: e.clone(),
                        target: true,
                        mode: Mode::Clean,
                    });
                } else {
                    plan.notes
                        .push(format!("Already clean: {}", e.target.display()));
                }
                return plan;
            }
            let check = (|| -> Result<()> {
                ensure!(e.kind != Kind::Main, "main checkout is protected");
                ensure!(!e.locked, "locked worktree; unlock it explicitly first");
                ensure!(
                    !self.root.starts_with(&e.path)
                        && !absolute(&std::env::current_dir()?)?.starts_with(&e.path),
                    "cannot remove the current working directory or its ancestor; run from the main checkout"
                );
                ensure!(
                    !self.common.starts_with(&e.path) && !self.main.starts_with(&e.path),
                    "repository metadata is protected"
                );
                ensure!(
                    !entries
                        .iter()
                        .any(|other| other.path != e.path && (other.path.starts_with(&e.path)
                            || (other.target.starts_with(&e.path) && other.target.try_exists().unwrap_or(true)))),
                    "contains another worktree or its Cargo target"
                );
                match e.kind {
                    Kind::Worktree => {
                        ensure!(
                            e.path.is_dir(),
                            "missing worktree; review its registration separately in the TUI"
                        );
                        ensure!(!e.prunable, "Git marks this registration as prunable but the path exists; inspect it first");
                        let dirty = self.dirty(e).unwrap_or(true);
                        ensure!(
                            !dirty || args.force,
                            "uncommitted or untracked files; pass --force to discard"
                        );
                        let state = self.state(e).unwrap_or_else(|_| "unknown".into());
                        ensure!(
                            args.force || state == "merged" || state == "pushed",
                            "commits are local-only; push them or pass --force"
                        );
                    }
                    Kind::Stale => ensure!(
                        args.force,
                        "stale files cannot be checked for uncommitted work; inspect them and pass --force"
                    ),
                    Kind::Orphan => {
                        ensure!(self.target_safe(e, entries), "unsafe orphan target path")
                    }
                    Kind::Main => unreachable!(),
                }
                if e.path.exists() {
                    preflight(&e.path, args.sudo)?;
                }
                Ok(())
            })();
            if let Err(err) = check {
                plan.errors.push(blocked(format!("{}: {err:#}", e.path.display())));
                return plan;
            }
            let target = !args.keep_target
                && e.kind != Kind::Orphan
                && e.target.is_dir()
                && self.target_safe(e, entries);
            if target {
                if let Err(err) = preflight(&e.target, args.sudo) {
                    plan.errors.push(blocked(format!("{}: {err:#}", e.target.display())));
                    return plan;
                }
            } else if e.kind != Kind::Orphan && e.target.is_dir() {
                plan.notes.push(format!(
                    "KEEP target (shared, protected, outside base or --keep-target): {}",
                    e.target.display()
                ));
            }
            if args.delete_branch
                && let Some(br) = &e.branch
            {
                plan.notes.push(format!("Delete local branch {br} after removing checkout (Git checks merge unless --force)."));
            }
            plan.items.push(Item {
                entry: e.clone(),
                target,
                mode: Mode::Remove,
            });
            plan
        }).collect();
        for part in parts {
            plan.items.extend(part.items);
            plan.errors.extend(part.errors);
            plan.notes.extend(part.notes);
        }
        Ok(plan)
    }
    pub fn execute(&self, plan: &Plan, args: &Args) -> Result<()> {
        plan.check_unblocked("plan")?;
        if plan.items.is_empty() {
            return Ok(());
        }
        if !args.yes {
            if args.quiet {
                println!(
                    "worktree-prune: {} candidate(s); run without --quiet to review",
                    plan.items.len()
                );
            } else {
                println!("Dry run: nothing removed. Pass --yes to apply.");
            }
            return Ok(());
        }
        let mut freed = 0;
        for item in &plan.items {
            let e = &item.entry;
            match e.kind {
                Kind::Worktree => {
                    let mut git = self.git();
                    git.args(["worktree", "remove"]);
                    if args.force {
                        git.arg("--force");
                    }
                    let result = output(git.arg("--").arg(&e.path));
                    if let Err(err) = result {
                        if self.registered()?.iter().any(|wt| wt.path == e.path) {
                            if args.sudo && preflight(&e.path, false).is_err() {
                                remove(&e.path, true)?;
                                let mut retry = self.git();
                                retry.args(["worktree", "remove"]);
                                if args.force {
                                    retry.arg("--force");
                                }
                                output(retry.arg("--").arg(&e.path))
                                    .context("Git refused removal; target kept")?;
                            } else {
                                return Err(err).context("Git refused removal; target kept");
                            }
                        } else {
                            remove(&e.path, args.sudo)?;
                        }
                    }
                }
                Kind::Stale => remove(&e.path, args.sudo)?,
                Kind::Orphan => {
                    freed += bytes(&e.path);
                    remove(&e.path, args.sudo)?;
                }
                Kind::Main => bail!("main checkout is protected"),
            }
            if item.target {
                // A concurrently created worktree may have claimed this target.
                let live = self.inventory(false)?;
                ensure!(
                    self.target_safe(e, &live),
                    "target became shared or protected; kept {}",
                    e.target.display()
                );
                freed += bytes(&e.target);
                remove(&e.target, args.sudo)?;
                if let Some(parent) = e.target.parent() {
                    let _ = fs::remove_dir(parent);
                }
            }
            if args.delete_branch
                && let Some(branch) = &e.branch
            {
                let result = output(self.git().args([
                    "branch",
                    if args.force { "-D" } else { "-d" },
                    "--",
                    branch,
                ]));
                if let Err(err) = result {
                    if !args.quiet {
                        eprintln!("Branch {branch} kept: {err}");
                    }
                    if args.force {
                        return Err(err);
                    }
                }
            }
            if !args.quiet {
                println!("Removed {}", e.path.display());
            }
        }
        // Do not globally prune unrelated missing or locked registrations.
        println!(
            "worktree-prune: removed {} item(s), {} apparent target size",
            plan.items.len(),
            human(freed)
        );
        Ok(())
    }
}

fn select_entries(entries: &[Entry], args: &Args) -> Result<(BTreeSet<usize>, Vec<Blocker>)> {
    let mut errors = Vec::new();
    let mut selected = BTreeSet::new();
    for arg in &args.worktrees {
        let resolved = absolute(arg)?;
        let exact: Vec<_> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.path == resolved)
            .map(|(i, _)| i)
            .collect();
        let matches: Vec<_> = if !exact.is_empty() {
            exact
        } else {
            entries
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    arg.components().count() == 1 && e.path.file_name() == Some(arg.as_os_str())
                })
                .map(|(i, _)| i)
                .collect()
        };
        if matches.len() == 1 {
            selected.insert(matches[0]);
        } else {
            errors.push(Blocker {
                path: arg.clone(),
                message: format!("{}: unknown or ambiguous worktree", arg.display()),
            });
        }
    }
    for (i, e) in entries.iter().enumerate() {
        if (args.stale && e.kind == Kind::Stale) || (args.orphans && e.kind == Kind::Orphan) {
            selected.insert(i);
        }
    }
    Ok((selected, errors))
}

/// A single inventory and removal plan spanning all discovered repositories.
pub struct Workspace {
    repos: Vec<Repo>,
}
impl Workspace {
    pub fn discover(path: &Path) -> Result<Self> {
        let root = absolute(path)?;
        ensure!(root.is_dir(), "not a directory: {}", root.display());
        let mut repos = Vec::new();
        let mut seen = BTreeSet::new();
        // Preserve invocation from a subdirectory or a linked worktree.
        if let Ok(mut repo) = Repo::open(&root) {
            repo.root = root.clone();
            seen.insert(repo.common.clone());
            repos.push(repo);
        }
        let mut walk = WalkDir::new(&root)
            .follow_links(false)
            .sort_by_file_name()
            .into_iter();
        while let Some(entry) = walk.next() {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    eprintln!("worktree-prune: cannot scan: {error}");
                    continue;
                }
            };
            if !entry.file_type().is_dir() {
                continue;
            }
            if entry.file_name() == ".git" {
                walk.skip_current_dir();
                continue;
            }
            let path = entry.path();
            let bare = path.join("HEAD").is_file()
                && path.join("objects").is_dir()
                && path.join("refs").is_dir();
            if path.join(".git").exists() || bare {
                match Repo::open(path) {
                    Ok(mut repo) => {
                        repo.root = root.clone();
                        if seen.insert(repo.common.clone()) {
                            repos.push(repo);
                        }
                    }
                    Err(error) => {
                        eprintln!("worktree-prune: skipping {}: {error:#}", path.display())
                    }
                }
                if bare {
                    walk.skip_current_dir();
                }
            }
        }
        Ok(Self { repos })
    }
    fn owner(&self, entry: &Entry) -> &Repo {
        self.repos
            .iter()
            .find(|r| r.common == entry.repository)
            .expect("inventory entry belongs to a discovered repository")
    }
    pub fn label(&self, entry: &Entry) -> String {
        if self.repos.len() == 1 {
            entry.name()
        } else {
            format!(
                "{} / {}",
                self.owner(entry)
                    .main
                    .strip_prefix(&self.owner(entry).root)
                    .ok()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(&self.owner(entry).main)
                    .display(),
                entry.name()
            )
        }
    }
    pub fn inventory(&self, orphans: bool) -> Result<Vec<Entry>> {
        let mut entries = Vec::new();
        let inventories: Vec<_> = self
            .repos
            .par_iter()
            .map(|repo| repo.inventory(orphans))
            .collect();
        // Resolve failures in repository order after every independent inventory completes.
        for inventory in inventories {
            entries.extend(inventory?);
        }
        let live: Vec<_> = entries
            .iter()
            .filter(|e| e.kind != Kind::Orphan)
            .cloned()
            .collect();
        let mut seen = BTreeSet::new();
        entries.retain(|e| {
            (e.kind != Kind::Orphan
                || !live
                    .iter()
                    .any(|other| other.claims(&e.path) || overlaps(&e.path, &other.path)))
                && seen.insert(e.path.clone())
        });
        Ok(entries)
    }
    pub fn state(&self, entry: &Entry) -> Result<String> {
        self.owner(entry).state(entry)
    }
    pub fn dirty(&self, entry: &Entry) -> Result<bool> {
        self.owner(entry).dirty(entry)
    }
    pub fn list(&self, entries: &[Entry], quiet: bool) {
        if quiet {
            return;
        }
        if self.repos.is_empty() {
            println!("No Git repositories found.");
        }
        for repo in &self.repos {
            println!("Repository: {}", repo.main.display());
            let own: Vec<_> = entries
                .iter()
                .filter(|e| e.repository == repo.common)
                .cloned()
                .collect();
            repo.list(&own, false);
        }
    }
    pub fn plan(&self, entries: &[Entry], args: &Args) -> Result<Plan> {
        let mut plan = Plan {
            items: vec![],
            errors: vec![],
            notes: vec![],
        };
        let (selected, errors) = select_entries(entries, args)?;
        plan.errors.extend(errors);

        if args.mode == Mode::Unregister {
            for i in selected {
                let entry = &entries[i];
                if entry.can_unregister() {
                    plan.items.push(Item {
                        entry: entry.clone(),
                        mode: Mode::Unregister,
                        target: false,
                    });
                } else {
                    plan.errors.push(Blocker {
                        path: entry.path.clone(),
                        message: format!(
                            "{}: not a missing, prunable worktree",
                            entry.path.display()
                        ),
                    });
                }
            }
            return Ok(plan);
        }

        let parts: Vec<_> = self
            .repos
            .par_iter()
            .map(|repo| {
                let mut local = args.clone();
                local.stale = false;
                local.orphans = false;
                local.worktrees = selected
                    .iter()
                    .map(|&i| &entries[i])
                    .filter(|e| e.repository == repo.common)
                    .map(|e| e.path.clone())
                    .collect();
                // All entries participate in overlap/shared-target checks across repositories.
                repo.plan(entries, &local)
            })
            .collect();
        for part in parts {
            let part = part?;
            plan.items.extend(part.items);
            plan.errors.extend(part.errors);
            plan.notes.extend(part.notes);
        }
        Ok(plan)
    }
    pub fn execute(&self, plan: &Plan, args: &Args) -> Result<()> {
        plan.check_unblocked("plan")?;
        if args.mode == Mode::Unregister {
            // Git can remove a live checkout too. Check each registration and
            // the missing path again immediately before the path-scoped command.
            for item in &plan.items {
                let entry = &item.entry;
                let repo = self.owner(entry);
                ensure!(
                    item.mode == Mode::Unregister
                        && repo.registered()?.contains(entry)
                        && entry.can_unregister(),
                    "registration changed, kept {}",
                    entry.path.display()
                );
                if args.yes {
                    output(
                        repo.git()
                            .args(["worktree", "remove", "--"])
                            .arg(&entry.path),
                    )
                    .with_context(|| {
                        format!("Git refused to unregister {}", entry.path.display())
                    })?;
                    println!("Unregistered {}", entry.path.display());
                }
            }
            return Ok(());
        }
        if args.mode == Mode::Clean {
            if !args.yes {
                if !args.quiet {
                    println!("Dry run: nothing removed. Pass --yes to apply.");
                }
                return Ok(());
            }
            // Re-read all repositories, including sharing and configured paths, before any removal.
            let fresh = self.inventory(false)?;
            let checked = self.plan(&fresh, args)?;
            checked.check_unblocked("clean plan")?;
            ensure!(
                checked.items.iter().all(|item| plan
                    .items
                    .iter()
                    .any(|old| old.mode == Mode::Clean
                        && old.entry.path == item.entry.path
                        && old.entry.target == item.entry.target)),
                "target paths changed after confirmation; review a new plan"
            );
            if !checked.items.is_empty() {
                let mut freed = 0;
                for item in &checked.items {
                    freed += bytes(&item.entry.target);
                    remove(&item.entry.target, args.sudo)?;
                    if !args.quiet {
                        println!(
                            "Cleaned {}; kept worktree {}",
                            item.entry.target.display(),
                            item.entry.path.display()
                        );
                    }
                }
                println!(
                    "worktree-prune: cleaned {} target(s), {} apparent target size",
                    checked.items.len(),
                    human(freed)
                );
            }
            return Ok(());
        }
        for repo in &self.repos {
            let part = Plan {
                items: plan
                    .items
                    .iter()
                    .filter(|i| i.entry.repository == repo.common)
                    .cloned()
                    .collect(),
                errors: vec![],
                notes: vec![],
            };
            repo.execute(&part, args)?;
        }
        Ok(())
    }
}

fn preflight(path: &Path, sudo: bool) -> Result<Vec<fs::File>> {
    let mut locks = Vec::new();
    // Conservative ownership check before Git can partially remove a checkout.
    let uid = unsafe { libc::geteuid() };
    let device = fs::symlink_metadata(path)?.dev();
    if !sudo
        && let Some(parent) = path.parent()
        && parent.exists()
    {
        let c = std::ffi::CString::new(parent.as_os_str().as_bytes())?;
        ensure!(
            unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) } == 0,
            "unwritable directory {}; pass --sudo",
            parent.display()
        );
    }
    for entry in WalkDir::new(path)
        .follow_links(false)
        .same_file_system(true)
    {
        let entry = match entry {
            Ok(e) => e,
            Err(_) if sudo => continue,
            Err(e) => {
                let p = e.path().unwrap_or(path);
                bail!("unreadable directory {}; pass --sudo ({e})", p.display());
            }
        };
        let meta = fs::symlink_metadata(entry.path())?;
        // Cargo leaves these files behind after a build. Only an active
        // advisory lock blocks removal, including when sudo is requested.
        if meta.is_file()
            && matches!(
                entry.file_name().as_bytes(),
                b".cargo-lock"
                    | b".cargo-build-lock"
                    | b".cargo-artifact-lock"
                    | b".zyphe-build.lock"
            )
        {
            let file = fs::File::options()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(entry.path())
                .with_context(|| format!("cannot check build lock {}", entry.path().display()))?;
            file.try_lock()
                .with_context(|| format!("cannot acquire build lock {}", entry.path().display()))?;
            locks.push(file);
        }
        ensure!(
            meta.dev() == device,
            "nested mount point: {}",
            entry.path().display()
        );
        if !sudo {
            ensure!(
                meta.uid() == uid,
                "foreign-owned path {}; pass --sudo",
                entry.path().display()
            );
            if meta.is_dir() {
                let c = std::ffi::CString::new(entry.path().as_os_str().as_bytes())?;
                ensure!(
                    unsafe { libc::access(c.as_ptr(), libc::R_OK | libc::W_OK | libc::X_OK) } == 0,
                    "unwritable directory {}; pass --sudo",
                    entry.path().display()
                );
            }
        }
    }
    Ok(locks)
}
fn remove(path: &Path, sudo: bool) -> Result<()> {
    if fs::symlink_metadata(path).is_err() {
        return Ok(());
    }
    // Keep the lock descriptors alive until the target is gone.
    let (_locks, elevated) = match preflight(path, false) {
        Ok(locks) => (locks, false),
        Err(_) if sudo => (preflight(path, true)?, true),
        Err(err) => return Err(err),
    };
    if elevated {
        let status = Command::new("sudo")
            .args(["rm", "-rf", "--one-file-system", "--"])
            .arg(path)
            .status()
            .context("cannot run sudo")?;
        ensure!(status.success(), "sudo rm failed for {}", path.display());
    } else {
        fs::remove_dir_all(path).with_context(|| format!("cannot remove {}", path.display()))?;
    }
    Ok(())
}
pub fn bytes(path: &Path) -> u64 {
    if !path.is_dir() {
        return 0;
    }
    Command::new("du")
        .args(["-sb", "--"])
        .arg(path)
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}
pub fn human(bytes: u64) -> String {
    let mut n = bytes as f64;
    let mut i = 0;
    let units = ["B", "KiB", "MiB", "GiB", "TiB"];
    while n >= 1024. && i < units.len() - 1 {
        n /= 1024.;
        i += 1;
    }
    format!("{n:.1} {}", units[i])
}
