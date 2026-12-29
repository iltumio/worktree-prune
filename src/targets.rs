use crate::prune::{Entry, Kind, human};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use std::{collections::BTreeMap, fs, path::Path, process::Command};

fn measure(path: &Path, btrfs: bool) -> Result<(u64, Option<u64>)> {
    let mut command = if btrfs {
        let mut cmd = Command::new("btrfs");
        cmd.args(["filesystem", "du", "-s", "--raw", "--"]);
        cmd
    } else {
        let mut cmd = Command::new("du");
        cmd.args(["-sb", "--"]);
        cmd
    };
    let out = command
        .env("LC_ALL", "C")
        .arg(path)
        .output()
        .with_context(|| format!("cannot run {command:?}"))?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let mut fields = text
        .lines()
        .nth(usize::from(btrfs))
        .context("missing size data")?
        .split_ascii_whitespace();
    let mut next = || -> Result<u64> { Ok(fields.next().context("missing size column")?.parse()?) };
    Ok((next()?, btrfs.then(next).transpose()?))
}

pub fn report(entries: &[Entry], btrfs: bool, quiet: bool) -> Result<()> {
    if quiet {
        return Ok(());
    }
    let mut targets = BTreeMap::<&Path, Vec<&Entry>>::new();
    for entry in entries {
        let path = &entry.target;
        if !path.try_exists()? || !path.is_dir() {
            continue;
        }
        // --orphans includes the parent slot, which can be empty after cleaning.
        if entry.kind == Kind::Orphan && fs::read_dir(path)?.next().is_none() {
            continue;
        }
        targets.entry(path).or_default().push(entry);
    }
    let mut rows = targets
        .into_par_iter()
        .map(|(path, owners)| {
            let (size, exclusive) = measure(path, btrfs)
                .with_context(|| format!("cannot measure {}", path.display()))?;
            Ok((size, exclusive, path, owners))
        })
        .collect::<Result<Vec<_>>>()?;
    rows.sort_by_key(|&(size, exclusive, path, _)| {
        (std::cmp::Reverse(exclusive.unwrap_or(size)), path)
    });
    if btrfs {
        println!("{:>12}  {:>12}  TARGET", "EXCLUSIVE", "TOTAL");
    } else {
        println!("{:>12}  TARGET", "APPARENT");
    }
    for (size, exclusive, path, owners) in rows {
        if let Some(value) = exclusive {
            print!("{:>12}  ", human(value));
        }
        let shared = if owners.len() > 1 { " [shared]" } else { "" };
        println!("{:>12}  {}{shared}", human(size), path.display());
        for entry in owners {
            if entry.kind == Kind::Orphan {
                println!("    Orphan");
            } else {
                println!(
                    "    {:?}  {}  {}",
                    entry.kind,
                    entry.branch.as_deref().unwrap_or("-"),
                    entry.path.display()
                );
            }
        }
    }
    Ok(())
}
