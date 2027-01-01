// SPDX-License-Identifier: AGPL-3.0-only
//! Git work that would be lost with its folder.
use std::collections::HashSet;
use std::path::Path;
use std::process::{Command, Stdio};

/// A checkout, or a repository without one.
struct Repo<'a> {
    folder: &'a Path,
    bare: bool,
}

/// Look at every repository in the job's folder, however deep. Returns what
/// exists nowhere else. A repository that Git cannot read counts too.
/// Of the checkout `sent`, the current commit and the files are elsewhere.
pub(super) fn find(work: &Path, sent: Option<&Path>) -> Option<String> {
    let sent = sent.and_then(|sent| sent.canonicalize().ok());
    let is_sent = |folder: &Path| sent.is_some() && folder.canonicalize().ok() == sent;
    // All of the slot goes, not only the folder for the work.
    let slot = work.parent().unwrap_or(work);
    let mut folders = vec![work.to_owned()];
    while let Some(folder) = folders.pop() {
        let bare = is_bare(&folder);
        // A repository among the files of another one, such as test data, is
        // as safe as those files are.
        let tracked = || {
            let (Some(around), Some(name)) = (folder.parent(), folder.file_name()) else {
                return false;
            };
            let head = Path::new(name).join("HEAD");
            let head = format!(":(literal){}", head.display());
            let around = Repo {
                folder: around,
                bare: false,
            };
            around
                .git(&["ls-files", "--error-unmatch", "--", &head])
                .is_some()
        };
        let checkout = folder.join(".git").symlink_metadata().is_ok();
        if checkout || (bare && !tracked()) {
            let repo = Repo {
                folder: &folder,
                bare: !checkout,
            };
            let unread = Some("Git cannot read the repository");
            if let Some(why) = look(&repo, slot, is_sent(&folder)).unwrap_or(unread) {
                return Some(why.into());
            }
        }
        // A submodule that is not checked out now still has its repository here.
        for inner in [".git/modules", "modules"] {
            if (bare || inner.starts_with('.')) && folder.join(inner).is_dir() {
                folders.push(folder.join(inner));
            }
        }
        if bare {
            continue;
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

fn is_bare(folder: &Path) -> bool {
    let has = |name| folder.join(name).is_dir();
    has("objects") && has("refs") && folder.join("HEAD").is_file()
}

fn look(repo: &Repo, slot: &Path, sent: bool) -> Option<Option<&'static str>> {
    let status = ["status", "--porcelain", "--untracked-files=normal"];
    if !sent && !repo.bare && !repo.git(&status)?.is_empty() {
        return Some(Some("uncommitted changes"));
    }
    if !sent && !repo.bare && hidden(repo)? {
        return Some(Some("uncommitted changes"));
    }
    // Branches of a linked worktree live in the repository it belongs to. Only
    // a detached commit would be lost with the folder.
    let linked = !repo.bare && linked(repo, slot)?;
    let mine: &[&str] = match (linked, sent) {
        (true, true) => &[],
        (true, false) => &["HEAD", "--not", "--branches", "--remotes"],
        (false, true) => &["--branches", "--not", "--remotes", "HEAD"],
        (false, false) => &["HEAD", "--branches", "--not", "--remotes"],
    };
    // On a branch without a commit, the other branches can still have some.
    let born = repo
        .git(&["rev-parse", "--verify", "--quiet", "HEAD"])
        .is_some();
    let mine = mine.iter().filter(|name| born || **name != "HEAD");
    let args: Vec<_> = ["rev-list", "--max-count=1"]
        .iter()
        .chain(mine)
        .chain(&["--"])
        .copied()
        .collect();
    if args.len() > 3 && !repo.git(&args)?.is_empty() {
        return Some(Some("commits that were not pushed"));
    }
    if !linked && tagged(repo, born)? {
        return Some(Some("commits that were not pushed"));
    }
    if !linked && !repo.git(&["stash", "list"])?.is_empty() {
        return Some(Some("a stash"));
    }
    Some(None)
}

/// Whether a file changed that Git was told not to look at again. Its status
/// does not show those.
fn hidden(repo: &Repo) -> Option<bool> {
    // `<tag> <mode> <id> <stage>\t<path>`, where `S` skips the file and a small
    // letter trusts it.
    let list = repo.git(&["ls-files", "-v", "-s", "-z"])?;
    for entry in list.split(|byte| *byte == 0) {
        if !entry
            .first()
            .is_some_and(|tag| *tag == b'S' || tag.is_ascii_lowercase())
        {
            continue;
        }
        let (about, name) = std::str::from_utf8(entry).ok()?.split_once('\t')?;
        let Ok(kind) = repo.folder.join(name).symlink_metadata() else {
            // Outside a sparse checkout, or removed. Nothing here to lose.
            continue;
        };
        if kind.is_dir() {
            // A submodule. It is looked at on its own.
            continue;
        }
        let now = repo.git(&["hash-object", "--", name])?;
        if about.split(' ').nth(2)?.as_bytes() != now.trim_ascii_end() {
            return Some(true);
        }
    }
    Some(false)
}

/// Whether this is a linked worktree of a repository that outlives the slot. A
/// submodule has a `.git` file too, but its repository is its own and goes with
/// the checkout around it.
fn linked(repo: &Repo, slot: &Path) -> Option<bool> {
    if !repo.folder.join(".git").is_file() {
        return Some(false);
    }
    let at = |which: &str| {
        let path = repo.git(&["rev-parse", "--path-format=absolute", which])?;
        let path = String::from_utf8(path).ok()?;
        Path::new(path.strip_suffix('\n')?).canonicalize().ok()
    };
    let (own, shared) = (at("--git-dir")?, at("--git-common-dir")?);
    Some(own != shared && !shared.starts_with(slot.canonicalize().ok()?))
}

/// Whether only a tag still holds a commit that was made here. A clone has
/// tags of its own whose commits are on no branch, and those do not count.
fn tagged(repo: &Repo, born: bool) -> Option<bool> {
    let args = ["rev-list", "--tags", "--not", "--branches", "--remotes"];
    let args = args.iter().chain(born.then_some(&"HEAD")).chain(&["--"]);
    let held = String::from_utf8(repo.git(&args.copied().collect::<Vec<_>>())?).ok()?;
    if held.is_empty() {
        return Some(false);
    }
    // How `HEAD` came to each commit it was at. Without that record, nothing
    // tells that the commits came from elsewhere.
    if !born || !repo.keeps_log() {
        return Some(true);
    }
    let log = repo.git(&["log", "-g", "--format=%H %gs", "HEAD", "--"])?;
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

impl Repo<'_> {
    fn keeps_log(&self) -> bool {
        self.git(&["reflog", "exists", "HEAD"]).is_some()
    }

    fn git(&self, args: &[&str]) -> Option<Vec<u8>> {
        let mut command = Command::new("git");
        for name in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
        ] {
            command.env_remove(name);
        }
        if self.bare {
            // The checkout that a submodule's repository names can be gone.
            command.env("GIT_DIR", ".").env("GIT_WORK_TREE", ".");
        }
        let output = command
            .current_dir(self.folder)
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
}
