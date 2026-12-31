// SPDX-License-Identifier: AGPL-3.0-only
//! Git work that would be lost with its folder.
use std::path::Path;
use std::process::{Command, Stdio};

/// Look at the job's folder and the folders directly in it. Returns what
/// exists nowhere else. A repository that Git cannot read counts too.
pub(super) fn find(work: &Path) -> Option<String> {
    let below = std::fs::read_dir(work).into_iter().flatten().flatten();
    let below = below
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path());
    std::iter::once(work.to_owned())
        .chain(below)
        .filter(|folder| folder.join(".git").symlink_metadata().is_ok())
        .find_map(|folder| look(&folder).unwrap_or(Some("Git cannot read the repository")))
        .map(Into::into)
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
    }
    if !linked && !git(folder, &["stash", "list"])?.is_empty() {
        return Some(Some("a stash"));
    }
    Some(None)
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
