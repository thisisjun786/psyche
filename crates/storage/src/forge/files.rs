// SPDX-License-Identifier: AGPL-3.0-only
//! Single files of a repository, for whoever has no clone. A writer names the
//! version it has read, so nobody's change is lost.
use super::{
    Caller, Forge, ForgeError,
    area::{Area, branch_name, commit_at, line, tip},
    command, git, history, invalid, output, path as text_of,
    pointer::Pointer,
};
use serde::Serialize;
use std::path::Path;
use tokio_postgres::Client;

type Result<T> = std::result::Result<T, ForgeError>;

const REGULAR: &str = "100644";
/// A file that is read at once is in memory. The plain routes take no larger one.
pub(super) const MOST: u64 = 100 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub path: String,
    /// The ID of the content, which a writer gives back.
    pub version: String,
    pub size: u64,
}

/// One file at one commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Text {
    pub bytes: Vec<u8>,
    pub version: String,
    pub commit: String,
}

/// One commit of a history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Change {
    pub commit: String,
    pub author: String,
    /// Seconds since 1970.
    pub at: i64,
    pub message: String,
}

fn no_file(path: &str) -> ForgeError {
    ForgeError::Missing(format!("file {path}"))
}

/// Refuse a commit that lacks something it needs. Git fetches one from a shallow
/// clone without its parents, and nobody could clone or back up the result.
fn whole(dir: &Path, commit: &str) -> Result<()> {
    // Git checks a push in the same way. What the branches have is whole already.
    let missing = ["rev-list", "--objects", "--quiet", commit, "--not", "--all"];
    git(dir, &missing, b"").map(drop).map_err(|_| {
        ForgeError::Invalid(format!(
            "the history of {commit} is not complete there. In a shallow clone, run \
             git fetch --unshallow first"
        ))
    })
}

/// The mode and ID of a file, if there is one.
fn found(dir: &Path, commit: &str, path: &str) -> Option<(String, String)> {
    let args = ["--literal-pathspecs", "ls-tree", "-z", "--full-tree"];
    let out = git(dir, &[&args[..], &[commit, "--", path]].concat(), b"").ok()?;
    let (about, name) = std::str::from_utf8(&out).ok()?.split_once('\t')?;
    let mut about = about.split(' ');
    let (mode, kind, id) = (about.next()?, about.next()?, about.next()?);
    (kind == "blob" && name == format!("{path}\0")).then(|| (mode.to_owned(), id.to_owned()))
}

impl Area {
    /// A commit, or the tip of a branch. Without either, the tip of the trunk.
    pub(super) fn at(&self, revision: Option<&str>) -> Result<String> {
        let name = revision.unwrap_or(&self.about.trunk);
        let full = name.len() == 40 && name.bytes().all(|b| b.is_ascii_hexdigit());
        tip(&self.dir, name)
            .or_else(|| full.then(|| commit_at(&self.dir, name)).flatten())
            .ok_or_else(|| ForgeError::Missing(format!("branch or commit {name}")))
    }
}

/// Make one commit on `branch` of the files that `edit` puts into the index.
fn save(
    dir: &Path,
    branch: &str,
    author: &str,
    message: &str,
    entries: &[(String, Option<(String, String)>)],
) -> Result<String> {
    let parent = tip(dir, branch).ok_or_else(|| ForgeError::Missing(format!("branch {branch}")))?;
    let index = dir.join("psyche-index");
    let run = |args: &[&str], input: &[u8]| {
        let mut command = command(dir);
        command
            .env("GIT_INDEX_FILE", &index)
            .env("GIT_AUTHOR_NAME", author)
            .args(args);
        output(command, input)
    };
    run(&["read-tree", &parent], b"")?;
    let mut lines = Vec::new();
    for (path, kept) in entries {
        let (mode, id) = match kept {
            Some((mode, id)) => (mode.as_str(), id.as_str()),
            None => ("0", "0000000000000000000000000000000000000000"),
        };
        lines.extend(format!("{mode} {id}\t{path}\0").bytes());
    }
    let refused = || ForgeError::Invalid("Git does not take a file of this name here".into());
    run(&["update-index", "-z", "--index-info"], &lines).map_err(|_| refused())?;
    let tree = run(&["write-tree"], b"")?;
    std::fs::remove_file(&index)?;
    let tree = history::oid(&tree)?;
    // Git only warns about a name such as `../a` or `.git/a` and leaves it out.
    if entries
        .iter()
        .any(|(path, kept)| found(dir, tree, path) != *kept)
    {
        return Err(refused());
    }
    // A file takes the place of a folder with its name, and of a file that its
    // own folder is named after. Nobody asked for that.
    let gone = [
        "diff-tree",
        "-r",
        "-z",
        "--no-renames",
        "--diff-filter=D",
        "--name-only",
    ];
    for path in git(dir, &[&gone[..], &[&parent, tree]].concat(), b"")?.split(|&b| b == 0) {
        let asked = |(name, kept): &(String, Option<_>)| kept.is_none() && name.as_bytes() == path;
        if !path.is_empty() && !entries.iter().any(asked) {
            let path = String::from_utf8_lossy(path);
            return Err(ForgeError::Conflict(format!("this would replace {path}")));
        }
    }
    if line(dir, &["rev-parse", &format!("{parent}^{{tree}}")]).as_deref() == Some(tree) {
        return Ok(parent);
    }
    let mut commit = command(dir);
    commit
        .env("GIT_AUTHOR_NAME", author)
        .args(["commit-tree", tree, "-p", &parent, "-F", "-"]);
    let commit = output(commit, message.as_bytes())?;
    let commit = history::oid(&commit)?.to_owned();
    let name = format!("refs/heads/{branch}");
    git(dir, &["update-ref", &name, &commit, &parent], b"")?;
    Ok(commit)
}

/// Git leaves out a name it cannot write into a commit.
pub(super) fn author(name: &str) -> String {
    let kept: String = name
        .chars()
        .filter(|c| !c.is_control() && !"<>".contains(*c))
        .collect();
    match kept.trim_matches(|c: char| c.is_whitespace() || ".,:;\"'".contains(c)) {
        "" => "Psyche".into(),
        kept => kept.to_owned(),
    }
}

impl Forge {
    pub async fn list(
        &self,
        db: &mut Client,
        repo: &str,
        at: Option<&str>,
        folder: Option<&str>,
    ) -> Result<Vec<Entry>> {
        let area = self.area(db, repo).await?;
        let commit = area.at(at)?;
        let folder = folder.map(|folder| format!("{}/", folder.trim_matches('/')));
        let folder = folder.filter(|folder| folder != "/");
        let args = [
            "--literal-pathspecs",
            "ls-tree",
            "-r",
            "-l",
            "-z",
            "--full-tree",
        ];
        let mut args = [&args[..], &[&commit, "--"]].concat();
        args.extend(folder.as_deref());
        let out = git(&area.dir, &args, b"")?;
        let mut entries = Vec::new();
        for line in String::from_utf8_lossy(&out).split_terminator('\0') {
            let (about, path) = line.split_once('\t').ok_or_else(invalid)?;
            // `<mode> blob <id> <size>`. A nested repository has no size.
            let about: Vec<_> = about.split_whitespace().collect();
            if let [_, "blob", id, size] = about[..] {
                entries.push(Entry {
                    path: path.to_owned(),
                    version: id.to_owned(),
                    size: size.parse().map_err(|_| invalid())?,
                });
            }
        }
        Ok(entries)
    }

    pub async fn read(
        &self,
        db: &mut Client,
        repo: &str,
        path: &str,
        at: Option<&str>,
    ) -> Result<Text> {
        let area = self.area(db, repo).await?;
        let commit = area.at(at)?;
        let (_, version) = found(&area.dir, &commit, path).ok_or_else(|| no_file(path))?;
        let bytes = git(&area.dir, &["cat-file", "blob", &version], b"")?;
        Ok(Text {
            bytes: self.whole(path, bytes).await?,
            version,
            commit,
        })
    }

    /// The file behind a pointer, or the same bytes if they are none.
    async fn whole(&self, path: &str, bytes: Vec<u8>) -> Result<Vec<u8>> {
        let pointer = Pointer::parse(&bytes).filter(|pointer| pointer.stored().is_some());
        let (Some(large), Some(pointer)) = (&self.large, pointer) else {
            return Ok(bytes);
        };
        if pointer.size > MOST {
            let why = format!(
                "{path} has {} bytes, too many to read at once",
                pointer.size
            );
            return Err(ForgeError::Invalid(why));
        }
        let scratch = self.scratch()?;
        let whole = scratch.0.join("whole");
        let mut file = tokio::fs::File::create_new(&whole).await?;
        large.read(&pointer, &mut file).await?;
        Ok(tokio::fs::read(whole).await?)
    }

    /// Save or delete one file. `expected` is the version the writer has read,
    /// or `None` if there was no such file.
    #[expect(
        clippy::too_many_arguments,
        reason = "each one is a separate fact about the write"
    )]
    pub async fn write(
        &self,
        db: &mut Client,
        caller: &Caller,
        repo: &str,
        branch: Option<&str>,
        path: &str,
        bytes: Option<&[u8]>,
        expected: Option<&str>,
        message: Option<&str>,
    ) -> Result<(Option<String>, String)> {
        let tx = db.transaction().await?;
        let (area, next) = self.change(&tx, repo).await?;
        let branch = branch.unwrap_or(&area.about.trunk).to_owned();
        caller.may_move(&area.about, &branch)?;
        branch_name(&branch)?;
        let parent = tip(&area.dir, &branch);
        let parent = parent.ok_or_else(|| ForgeError::Missing(format!("branch {branch}")))?;
        let there = found(&area.dir, &parent, path);
        let now = there.as_ref().map(|(_, id)| id.as_str());
        if now != expected {
            return Err(ForgeError::Conflict(match now {
                Some(now) => format!("{path} is at version {now} now"),
                None => format!("{path} is not there any more"),
            }));
        }
        let verb = match (bytes, &there) {
            (None, None) => return Err(no_file(path)),
            (None, _) => "Delete",
            (_, None) => "Add",
            _ => "Change",
        };
        let kept = match bytes {
            None => None,
            Some(bytes) => {
                let pointer = match &self.large {
                    Some(large) if bytes.len() as u64 > large.threshold.bytes() => {
                        Some(large.put(bytes).await?.text())
                    }
                    _ => None,
                };
                let bytes = pointer.as_ref().map_or(bytes, String::as_bytes);
                let id = git(&next.dir, &["hash-object", "-w", "--stdin"], bytes)?;
                let mode = there.map_or(REGULAR.to_owned(), |(mode, _)| mode);
                Some((mode, history::oid(&id)?.to_owned()))
            }
        };
        let version = kept.as_ref().map(|(_, id)| id.clone());
        let message = message.map_or_else(|| format!("{verb} {path}"), ToOwned::to_owned);
        let entry = [(path.to_owned(), kept)];
        let commit = save(&next.dir, &branch, &author(&caller.name), &message, &entry)?;
        if commit != parent {
            self.pushed(&tx, caller, (&area, &next.dir), &commit)
                .await?;
            self.land(tx, &area, next).await?;
        }
        Ok((version, commit))
    }

    /// Bring back what one commit deleted, in one commit.
    pub async fn restore(
        &self,
        db: &mut Client,
        caller: &Caller,
        repo: &str,
        commit: &str,
    ) -> Result<(Vec<String>, String)> {
        let tx = db.transaction().await?;
        let (area, next) = self.change(&tx, repo).await?;
        let branch = area.about.trunk.clone();
        caller.may_move(&area.about, &branch)?;
        let commit = area.at(Some(commit))?;
        let parent = format!("{commit}^");
        let deleted = ["diff-tree", "-r", "-z", "--no-renames", "--name-only"];
        let deleted = [&deleted[..], &["--diff-filter=D", &parent, &commit]].concat();
        let nothing = || ForgeError::Invalid(format!("commit {commit} deleted nothing"));
        let list = git(&area.dir, &deleted, b"").map_err(|_| nothing())?;
        let list = String::from_utf8(list).map_err(|_| invalid())?;
        let now = area.at(None)?;
        let mut entries = Vec::new();
        for path in list.split_terminator('\0') {
            if found(&area.dir, &now, path).is_some() {
                let why = format!("{path} is there again");
                return Err(ForgeError::Conflict(why));
            }
            if let Some(old) = found(&area.dir, &parent, path) {
                entries.push((path.to_owned(), Some(old)));
            }
        }
        if entries.is_empty() {
            return Err(nothing());
        }
        let message = format!("Restore what {} deleted", &commit[..12]);
        let made = save(
            &next.dir,
            &branch,
            &author(&caller.name),
            &message,
            &entries,
        )?;
        self.land(tx, &area, next).await?;
        Ok((entries.into_iter().map(|(path, _)| path).collect(), made))
    }

    /// The newest commits first, of all files or of one.
    pub async fn history(
        &self,
        db: &mut Client,
        repo: &str,
        at: Option<&str>,
        path: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Change>> {
        let area = self.area(db, repo).await?;
        let commit = area.at(at)?;
        let limit = format!("-{}", limit.clamp(1, 1000));
        let args = ["--literal-pathspecs", "log", "-z", "--encoding=UTF-8"];
        let form = "--format=%H%x1f%an%x1f%at%x1f%B";
        let mut args = [&args[..], &[form, &limit, &commit, "--"]].concat();
        args.extend(path);
        let out = git(&area.dir, &args, b"")?;
        let out = String::from_utf8_lossy(&out).into_owned();
        let changes = out.split('\0').filter(|entry| !entry.is_empty());
        changes
            .map(|entry| {
                let fields: Vec<_> = entry.splitn(4, '\x1f').collect();
                let [commit, author, at, message] = fields[..] else {
                    return Err(invalid().into());
                };
                Ok(Change {
                    commit: commit.to_owned(),
                    author: author.to_owned(),
                    at: at.parse().map_err(|_| invalid())?,
                    message: message.trim_end().to_owned(),
                })
            })
            .collect()
    }

    pub async fn branches(&self, db: &mut Client, repo: &str) -> Result<Vec<(String, String)>> {
        let area = self.area(db, repo).await?;
        let args = ["for-each-ref", "--format=%(objectname) %(refname:lstrip=2)"];
        let out = git(&area.dir, &[&args[..], &["refs/heads/"]].concat(), b"")?;
        let out = String::from_utf8_lossy(&out).into_owned();
        let split = |line: &str| {
            let (id, name) = line.split_once(' ')?;
            Some((name.to_owned(), id.to_owned()))
        };
        Ok(out.lines().filter_map(split).collect())
    }

    /// Take a branch from another folder, such as what came from another host.
    /// It only moves forward.
    pub async fn take(
        &self,
        db: &mut Client,
        caller: &Caller,
        repo: &str,
        branch: &str,
        from: &Path,
        commit: &str,
    ) -> Result<()> {
        branch_name(branch)?;
        caller.may_move(&self.repository(db, repo).await?, branch)?;
        // A long upload must not keep a transaction open.
        let brought = self.bring(repo, from).await?;
        let tx = db.transaction().await?;
        let (area, next) = self.change(&tx, repo).await?;
        caller.may_move(&area.about, branch)?;
        let before = tip(&area.dir, branch);
        if before.as_deref() == Some(commit) {
            return Ok(());
        }
        let args = ["fetch", "--quiet", "--no-tags", "--no-write-fetch-head"];
        let from = from.canonicalize()?;
        git(
            &next.dir,
            &[&args[..], &["--", text_of(&from)?, commit]].concat(),
            b"",
        )?;
        whole(&next.dir, commit)?;
        if let Some(before) = &before {
            let ancestor = ["merge-base", "--is-ancestor", before, commit];
            git(&next.dir, &ancestor, b"").map_err(|_| {
                ForgeError::Conflict(format!("{branch} has commits that {commit} lacks"))
            })?;
        }
        git(
            &next.dir,
            &["update-ref", &format!("refs/heads/{branch}"), commit],
            b"",
        )?;
        self.pushed(&tx, caller, (&area, &next.dir), commit).await?;
        self.land(tx, &area, next).await?;
        // The push is out. Bytes that stay in the folder only take room.
        let _ = self.brought(repo, brought).await;
        Ok(())
    }

    /// The folder of a repository, to read from while another program sends it on.
    pub async fn folder(&self, db: &mut Client, repo: &str) -> Result<std::path::PathBuf> {
        Ok(self.area(db, repo).await?.dir)
    }
}
