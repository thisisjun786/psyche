// SPDX-License-Identifier: AGPL-3.0-only
//! Keep a job's checkout and a remote repository in step.
//!
//! [`Checkout`] works on any Git checkout with the person's own Git settings
//! and sign-in, on any server that speaks Git. It never asks for a password.
//! Every change is all or nothing. A push names the commit it expects on the
//! server, and if its answer is lost, the server is asked what happened.
//!
//! A push is an outside act. Whether it may happen is the core's decision.
use crate::run::{Output, run};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// What a caller inside a Git hook has set for the repository of that hook. Remove
/// them for a command in any other folder, or Git works on the hook's repository.
/// The person's own settings and sign-in are not among them.
pub const ELSEWHERE: [&str; 14] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_QUARANTINE_PATH",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CONFIG",
    "GIT_GRAFT_FILE",
    "GIT_SHALLOW_FILE",
    "GIT_REPLACE_REF_BASE",
];

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    /// Git's own explanation. An address in it carries no login.
    #[error("git {act} failed: {why}")]
    Git { act: String, why: String },
    #[error("git {act} did not end in time")]
    TimedOut { act: String },
    #[error("{0} is not a valid name")]
    Name(String),
    #[error("the checkout has uncommitted changes")]
    Dirty,
    /// Someone's own operation. It is neither used nor ended.
    #[error("a merge, rebase or similar is under way: finish or abort it first")]
    UnderWay,
    #[error("the work is already there, but no merge commit brought it in")]
    NoMerge,
    #[error("changes on both sides touch {}", .0.join(", "))]
    Conflict(Vec<String>),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum PushError {
    /// Nothing changed on the server. It has this commit now, or no such branch.
    #[error("the branch moved on the server, to {}", .found.as_deref().unwrap_or("nothing"))]
    Moved { found: Option<String> },
    /// Nothing changed on the server.
    #[error("the server refused the push: {0}")]
    Refused(String),
    /// The answer was lost, and the branch is not at the commit or cannot be
    /// asked. Someone may have added to it since. Look with [`Checkout::remote_head`] before you go on.
    /// Pushing again with the same `expected` cannot overwrite anything.
    #[error("it is unknown whether the push arrived: {0}")]
    Unknown(String),
    #[error(transparent)]
    Before(#[from] SyncError),
}

/// What the server confirmed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pushed {
    pub branch: String,
    /// What was there before. Push it back to undo this.
    pub before: Option<String>,
    pub commit: String,
}

/// Commits on one side only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Standing {
    pub ahead: u32,
    pub behind: u32,
}

type Result<T> = std::result::Result<T, SyncError>;

/// Files that Git keeps while something is unfinished.
const UNDER_WAY: [&str; 5] = [
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "rebase-merge",
    "rebase-apply",
];

#[derive(Clone, Debug)]
pub struct Checkout {
    dir: PathBuf,
    remote: String,
    limit: Duration,
}

impl Checkout {
    /// `remote` is the name of a configured remote, such as `origin`.
    ///
    /// # Errors
    /// Fails if the folder is no checkout or has no such remote.
    pub fn open(dir: &Path, remote: &str) -> Result<Self> {
        if remote.is_empty() || remote.starts_with('-') {
            return Err(SyncError::Name(remote.into()));
        }
        let checkout = Self {
            dir: dir.canonicalize()?,
            remote: remote.into(),
            limit: Duration::from_secs(600),
        };
        checkout.git(&["remote", "get-url", remote])?;
        Ok(checkout)
    }

    /// How long one exchange with the server may take. Ten minutes by default.
    #[must_use]
    pub fn with_limit(mut self, limit: Duration) -> Self {
        self.limit = limit;
        self
    }

    /// Fetch one branch and return its newest commit. Nothing else changes.
    ///
    /// # Errors
    /// Fails if the server or the branch cannot be reached.
    pub fn fetch(&self, branch: &str) -> Result<String> {
        self.name(branch)?;
        let tracking = self.tracking(branch);
        let refspec = format!("+refs/heads/{branch}:{tracking}");
        self.git(&["fetch", "--quiet", "--no-tags", &self.remote, &refspec])?;
        self.commit(&tracking)
    }

    /// What the server has now, without fetching it.
    ///
    /// # Errors
    /// Fails if the server cannot be reached.
    pub fn remote_head(&self, branch: &str) -> Result<Option<String>> {
        self.name(branch)?;
        let name = format!("refs/heads/{branch}");
        let listed = self.git(&["ls-remote", &self.remote, &name])?;
        // The pattern also matches longer names that end the same way.
        Ok(listed.lines().find_map(|line| {
            let (id, found) = line.split_once('\t')?;
            (found == name).then(|| id.into())
        }))
    }

    /// The commit the checkout is on.
    ///
    /// # Errors
    /// Fails if there is no commit.
    pub fn head(&self) -> Result<String> {
        self.commit("HEAD")
    }

    /// How far the checkout and the last fetched `branch` are apart.
    ///
    /// # Errors
    /// Fails if the branch was never fetched.
    pub fn standing(&self, branch: &str) -> Result<Standing> {
        self.name(branch)?;
        let range = format!("HEAD...{}", self.tracking(branch));
        let counts = self.git(&["rev-list", "--left-right", "--count", &range])?;
        let mut counts = counts.split_whitespace().map(str::parse);
        match (counts.next(), counts.next()) {
            (Some(Ok(ahead)), Some(Ok(behind))) => Ok(Standing { ahead, behind }),
            _ => Err(failed("rev-list", "unexpected output")),
        }
    }

    /// Files that a merge with the last fetched `branch` could not combine.
    /// Changes nothing.
    ///
    /// # Errors
    /// Fails if the branch was never fetched.
    pub fn conflicts(&self, branch: &str) -> Result<Vec<String>> {
        self.name(branch)?;
        match self.merged_tree("HEAD", &self.tracking(branch)) {
            Ok(_) => Ok(Vec::new()),
            Err(SyncError::Conflict(files)) => Ok(files),
            Err(error) => Err(error),
        }
    }

    /// Put the checkout's own commits on top of the last fetched `branch`.
    /// Returns the new commit.
    ///
    /// # Errors
    /// Fails if there are uncommitted changes, a conflict or an unfinished rebase. The checkout is
    /// then as it was.
    pub fn rebase(&self, branch: &str) -> Result<String> {
        self.name(branch)?;
        self.clean()?;
        let onto = self.tracking(branch);
        self.commit(&onto)?;
        // Settings can also move other branches or fold commits together.
        let args = [
            "rebase",
            "--quiet",
            "--no-autostash",
            "--no-autosquash",
            "--no-update-refs",
            &onto,
        ];
        self.change(&args, &onto)
    }

    /// Merge the last fetched `branch` into the checkout.
    ///
    /// # Errors
    /// As for [`Self::rebase`].
    pub fn merge(&self, branch: &str) -> Result<String> {
        self.name(branch)?;
        self.clean()?;
        let from = self.tracking(branch);
        self.commit(&from)?;
        // `branch.<name>.mergeOptions` can ask for a merge without a commit.
        let args = [
            "merge",
            "--quiet",
            "--no-edit",
            "--commit",
            "--no-squash",
            &from,
        ];
        self.change(&args, &from)
    }

    /// Push the checkout's commit to `branch`. `expected` is the commit you
    /// last saw there, or `None` for a new branch. Anything else there stays.
    ///
    /// # Errors
    /// Says whether nothing changed or the outcome is unknown.
    pub fn push(
        &self,
        branch: &str,
        expected: Option<&str>,
    ) -> std::result::Result<Pushed, PushError> {
        let commit = self.head()?;
        self.push_commit(&commit, branch, expected)
    }

    pub(crate) fn push_commit(
        &self,
        commit: &str,
        branch: &str,
        expected: Option<&str>,
    ) -> std::result::Result<Pushed, PushError> {
        self.name(branch)?;
        if let Some(expected) = expected
            && !id(expected)
        {
            return Err(SyncError::Name(expected.into()).into());
        }
        let done = || Pushed {
            branch: branch.into(),
            before: expected.map(Into::into),
            commit: commit.into(),
        };
        let target = format!("refs/heads/{branch}");
        let lease = format!(
            "--force-with-lease={target}:{}",
            expected.unwrap_or_default()
        );
        let refspec = format!("{commit}:{target}");
        let pushed = self.git(&[
            "push",
            "--quiet",
            // Settings can add tags and submodules to what is pushed.
            "--no-tags",
            "--no-follow-tags",
            "--no-recurse-submodules",
            &lease,
            &self.remote,
            &refspec,
        ]);
        let why = match pushed {
            Ok(_) => return Ok(done()),
            Err(error) => error.to_string(),
        };
        // Only a rejection says that nothing arrived. Without one, a newer commit
        // there may well stand on top of this one.
        let rejected = why.contains("rejected]");
        match self.remote_head(branch) {
            Ok(found) if found.as_deref() == Some(commit) => Ok(done()),
            Ok(found) if rejected && found.as_deref() == expected => Err(PushError::Refused(why)),
            Ok(found) if rejected => Err(PushError::Moved { found }),
            _ => Err(PushError::Unknown(why)),
        }
    }

    /// A merge commit of two commits, made without touching any file.
    pub(crate) fn merge_commit(&self, base: &str, head: &str, message: &str) -> Result<String> {
        let tree = self.merged_tree(base, head)?;
        self.git(&["commit-tree", &tree, "-p", base, "-p", head, "-m", message])
    }

    /// The merge that brought `head` into `base`, if `base` has it.
    ///
    /// # Errors
    /// Fails if `base` has it without a merge, as no commit undoes that alone.
    pub(crate) fn merge_of(&self, head: &str, base: &str) -> Result<Option<String>> {
        let out = self.run(&["merge-base", "--is-ancestor", head, base])?;
        match out.status.code() {
            Some(0) => {}
            Some(1) => return Ok(None),
            _ => return Err(failed("merge-base", &out.errors)),
        }
        // The oldest commit of the branch itself that already has `head`.
        let range = format!("{head}..{base}");
        let args = ["rev-list", "--first-parent", "--ancestry-path", &range];
        let path = self.git(&args)?;
        let Some(first) = path.lines().last() else {
            return Err(SyncError::NoMerge);
        };
        // The branch itself stood on `head`, and this only came next.
        if self.commit(&format!("{first}^1"))? == head {
            return Err(SyncError::NoMerge);
        }
        Ok(Some(first.into()))
    }

    /// Whether `commit` is `old` or has it in its history.
    ///
    /// # Errors
    /// Fails if `commit` is not here. An unknown `old` is in no history.
    pub fn holds(&self, commit: &str, old: &str) -> Result<bool> {
        self.commit(commit)?;
        if !self
            .run(&["cat-file", "-e", &format!("{old}^{{commit}}")])?
            .status
            .success()
        {
            return Ok(false);
        }
        let out = self.run(&["merge-base", "--is-ancestor", old, commit])?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(failed("merge-base", &out.errors)),
        }
    }

    fn merged_tree(&self, base: &str, head: &str) -> Result<String> {
        let out = self.run(&[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            base,
            head,
        ])?;
        let mut fields = out.text.split('\0').filter(|field| !field.is_empty());
        match (out.status.code(), fields.next()) {
            (Some(0), Some(tree)) => Ok(tree.into()),
            (Some(1), Some(_)) => Err(SyncError::Conflict(fields.map(Into::into).collect())),
            _ => Err(failed("merge-tree", &out.errors)),
        }
    }

    /// Afterwards the checkout's commit holds `other`, or nothing changed.
    fn change(&self, args: &[&str], other: &str) -> Result<String> {
        let act = args[0];
        let before = self.head()?;
        let error = match self.git(args) {
            Ok(_) => {
                let holds = ["merge-base", "--is-ancestor", other, "HEAD"];
                if self.run(&holds)?.status.success() && !self.under_way()? {
                    return self.head();
                }
                failed(act, "it ended without a commit")
            }
            Err(error) => error,
        };
        let files = self.git(&["diff", "--name-only", "--diff-filter=U", "-z"]);
        // It is not under way if it never began.
        let _ = self.git(&[act, "--abort"]);
        if self.head()? != before {
            return Err(failed(act, "the checkout could not be put back"));
        }
        let files: Vec<String> = files?
            .split('\0')
            .filter(|name| !name.is_empty())
            .map(Into::into)
            .collect();
        Err(if files.is_empty() {
            error
        } else {
            SyncError::Conflict(files)
        })
    }

    /// Untracked files do not count. Git itself refuses to overwrite them.
    fn clean(&self) -> Result<()> {
        if self.under_way()? {
            return Err(SyncError::UnderWay);
        }
        let changes = self.git(&["status", "--porcelain", "--untracked-files=no"])?;
        if changes.is_empty() {
            Ok(())
        } else {
            Err(SyncError::Dirty)
        }
    }

    fn under_way(&self) -> Result<bool> {
        for name in UNDER_WAY {
            let path = self.git(&["rev-parse", "--git-path", name])?;
            if self.dir.join(path).exists() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn tracking(&self, branch: &str) -> String {
        format!("refs/remotes/{}/{branch}", self.remote)
    }

    fn commit(&self, name: &str) -> Result<String> {
        let name = format!("{name}^{{commit}}");
        self.git(&["rev-parse", "--verify", &name])
    }

    fn name(&self, branch: &str) -> Result<()> {
        let full = format!("refs/heads/{branch}");
        if branch.starts_with('-') || !self.run(&["check-ref-format", &full])?.status.success() {
            return Err(SyncError::Name(branch.into()));
        }
        Ok(())
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        let out = self.run(args)?;
        if out.status.success() {
            let text = out.text;
            Ok(text.strip_suffix('\n').unwrap_or(&text).into())
        } else {
            Err(failed(args[0], &out.errors))
        }
    }

    fn run(&self, args: &[&str]) -> Result<Output> {
        let mut command = Command::new("git");
        for name in ELSEWHERE {
            command.env_remove(name);
        }
        command
            .current_dir(&self.dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_EDITOR", "true")
            .args(["-c", "core.hooksPath=/dev/null"])
            .env("LC_ALL", "C")
            .args(args);
        run(command, self.limit)?.ok_or_else(|| SyncError::TimedOut {
            act: args[0].into(),
        })
    }
}

fn failed(act: &str, why: &str) -> SyncError {
    SyncError::Git {
        act: act.into(),
        why: without_logins(why.trim()),
    }
}

/// Git repeats the address it was given, which can hold a token.
fn without_logins(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (before, after) = rest.split_at(at + 3);
        out.push_str(before);
        let end = after
            .find(|c: char| c == '/' || c.is_whitespace() || c == '\'')
            .unwrap_or(after.len());
        rest = after[..end].rfind('@').map_or(after, |at| &after[at + 1..]);
    }
    out.push_str(rest);
    out
}

fn id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::without_logins;

    #[test]
    fn an_error_never_repeats_a_login() {
        assert_eq!(
            without_logins("fatal: 'https://me:tok@en@host.example/a/b' and ssh://git@h/x"),
            "fatal: 'https://host.example/a/b' and ssh://h/x"
        );
        assert_eq!(without_logins("no address a@b"), "no address a@b");
    }
}
