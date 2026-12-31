// SPDX-License-Identifier: AGPL-3.0-only
//! Git work that would be lost with its folder.
use std::collections::HashSet;
use std::path::Path;
use std::process::{Command, Stdio};

/// Look at every repository in the job's folder, however deep. Returns what
/// exists nowhere else. A repository that Git cannot read counts too.
pub(super) fn find(work: &Path) -> Option<String> {
    let mut folders = vec![work.to_owned()];
    while let Some(folder) = folders.pop() {
        if folder.join(".git").symlink_metadata().is_ok()
            && let Some(why) = look(&folder).unwrap_or(Some("Git cannot read the repository"))
        {
            return Some(why.into());
        }
        // Links are not folders here, so this stays inside.
        let below = std::fs::read_dir(&folder).into_iter().flatten().flatten();
        let below = below
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter(|entry| entry.file_name() != ".git")
            .map(|entry| entry.path());
        folders.extend(below);
    }
    None
}

fn look(folder: &Path) -> Option<Option<&'static str>> {
    if !git(
        folder,
        &["status", "--porcelain", "--untracked-files=normal"],
    )?
    .is_empty()
    {
        return Some(Some("uncommitted changes"));
    }
    // Branches of a linked worktree live in the repository it belongs to. Only
    // a detached commit would be lost with the folder.
    let linked = folder.join(".git").is_file();
    let mine: &[&str] = if linked {
        &["HEAD", "--not", "--branches", "--remotes"]
    } else {
        &["HEAD", "--branches", "--not", "--remotes"]
    };
    // A repository without a commit has nothing to lose.
    if git(folder, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_some() {
        let args = [&["rev-list", "--max-count=1"], mine].concat();
        if !git(folder, &args)?.is_empty() {
            return Some(Some("commits that were not pushed"));
        }
        if !linked && tagged(folder)? {
            return Some(Some("commits that were not pushed"));
        }
    }
    if !linked && !git(folder, &["stash", "list"])?.is_empty() {
        return Some(Some("a stash"));
    }
    Some(None)
}

/// Whether only a tag still holds a commit that was made here. A clone has
/// tags of its own whose commits are on no branch, and those do not count.
fn tagged(folder: &Path) -> Option<bool> {
    let args = ["rev-list", "--tags", "--not", "--branches", "--remotes"];
    let held = String::from_utf8(git(folder, &args)?).ok()?;
    if held.is_empty() {
        return Some(false);
    }
    // How `HEAD` came to each commit it was at.
    let log = git(folder, &["log", "-g", "--format=%H %gs", "HEAD"])?;
    let log = String::from_utf8_lossy(&log).into_owned();
    let made: HashSet<_> = log
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter(|(_, how)| {
            !["checkout:", "clone:", "reset:"]
                .iter()
                .any(|act| how.starts_with(act))
        })
        .map(|(id, _)| id)
        .collect();
    Some(held.lines().any(|id| made.contains(id)))
}

fn git(folder: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut command = Command::new("git");
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
    ] {
        command.env_remove(name);
    }
    let output = command
        .current_dir(folder)
        // The job wrote this repository's settings. Start none of its programs.
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}
