// SPDX-License-Identifier: AGPL-3.0-only
//! A checkout as one bundle: its branch, its history and what is not
//! committed yet. The checkout it is taken from does not change.
//!
//! Remotes and their addresses stay behind, because an address can hold a
//! login. Ignored files and the content of submodules do too.
use super::pointer::{self, Pointer};
use super::{command, output};
use crate::recovery::Error;
use psys_contract::handoff::{Blob, Code};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    #[error("the checkout has no commit yet")]
    Empty,
    #[error("a merge, rebase or similar is under way: finish or abort it first")]
    UnderWay,
    #[error("{0} is a repository of its own with changes that would be lost")]
    Nested(String),
    #[error("the bundle does not hold the named commits")]
    Mismatch,
    #[error(transparent)]
    Git(#[from] Error),
}

impl From<std::io::Error> for SnapshotError {
    fn from(error: std::io::Error) -> Self {
        Self::Git(error.into())
    }
}

type Result<T> = std::result::Result<T, SnapshotError>;

pub(crate) struct Taken {
    branch: Option<String>,
    head: String,
    uncommitted: Option<String>,
    shallow: Vec<String>,
    /// Which of the separate files the code holds itself, as Git tracks them.
    pub(crate) held: Vec<String>,
    /// Files whose bytes the code only points to.
    pub(crate) pointers: Vec<(String, Pointer)>,
    /// The bytes of Git LFS that may be on no server: what the index, the last
    /// commit and the commits of no remote point to, and where they are.
    pub(crate) large: Vec<(PathBuf, Pointer)>,
}

impl Taken {
    pub(crate) fn code(self, bundle: Blob) -> Code {
        Code {
            bundle,
            branch: self.branch,
            head: self.head,
            uncommitted: self.uncommitted,
            shallow: self.shallow,
            large: Vec::new(),
        }
    }
}

/// Files that Git keeps while something is unfinished.
pub(super) const UNDER_WAY: [&str; 5] = [
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "rebase-merge",
    "rebase-apply",
];

fn text(command: Command) -> Result<String> {
    let bytes = output(command, b"")?;
    let text = String::from_utf8(bytes).map_err(|_| super::invalid())?;
    Ok(text.strip_suffix('\n').unwrap_or(&text).to_owned())
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let mut command = command(dir);
    command.args(args);
    text(command)
}

/// A path in the person's own settings. Everything else here runs without them.
fn setting(work: &Path, name: &str) -> Option<String> {
    let asked = Command::new("git")
        .current_dir(work)
        .args(["config", "--path", "--get", name])
        .env_remove("GIT_DIR")
        .output()
        .ok()?;
    let path = String::from_utf8(asked.stdout).ok()?;
    let found = asked.status.success();
    found.then(|| path.trim_end_matches('\n').into())
}

/// Where Git looks for a file of the person's own unless a setting moved it.
fn usual(name: &str) -> Option<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    let config = set("XDG_CONFIG_HOME").map(PathBuf::from);
    let config = config.or_else(|| Some(PathBuf::from(set("HOME")?).join(".config")));
    Some(config?.join("git").join(name))
}

/// The file with the person's own ignore rules. What they ignore must not travel.
fn ignore_rules(work: &Path) -> Option<PathBuf> {
    match setting(work, "core.excludesFile") {
        Some(path) => Some(work.join(path)),
        None => usual("ignore"),
    }
}

/// The file with the person's own attributes, whatever a folder says.
pub(super) fn attributes() -> Option<PathBuf> {
    let asked = Command::new("git")
        .args(["config", "--global", "--path", "--get"])
        .arg("core.attributesFile")
        .output();
    let moved = asked.ok().filter(|asked| asked.status.success());
    let moved = moved.and_then(|asked| String::from_utf8(asked.stdout).ok());
    match moved {
        Some(path) => Some(path.trim_end_matches('\n').into()),
        None => usual("attributes"),
    }
}

/// Git can be told not to look at a file again. Its changes would be lost, so
/// look at each one that is there. One outside a sparse checkout stays as it is.
fn show_hidden(work: &Path, git: impl Fn(&[&str]) -> Command) -> Result<()> {
    // `<tag> <mode> <id> <stage>\t<path>`, where `S` skips the file and a small
    // letter trusts it.
    let list = text(git(&["ls-files", "-v", "-s", "-z"]))?;
    let hidden: String = list
        .split('\0')
        .filter_map(|entry| entry.split_once(' '))
        .filter(|(tag, _)| *tag == "S" || tag.starts_with(|tag: char| tag.is_lowercase()))
        .filter_map(|(_, entry)| Some((entry, entry.split_once('\t')?.1)))
        .filter(|(_, name)| work.join(name).symlink_metadata().is_ok())
        .map(|(entry, _)| format!("{entry}\0"))
        .collect();
    if !hidden.is_empty() {
        // The same entries without the flags, and without what Git remembers
        // of the files.
        let replace = git(&["update-index", "-z", "--index-info"]);
        output(replace, hidden.as_bytes())?;
    }
    Ok(())
}

/// Where Git LFS keeps what it has of a repository whose Git folder is `shared`.
pub(super) fn lfs_objects(work: &Path, shared: &Path) -> PathBuf {
    match setting(work, "lfs.storage") {
        Some(moved) => shared.join(moved).join("objects"),
        None => shared.join("lfs/objects"),
    }
}

/// What Git LFS keeps in this repository and a server may not have.
fn large(work: &Path, git: impl Fn(&[&str]) -> Command) -> Result<Vec<(PathBuf, Pointer)>> {
    let shared = text(git(&["rev-parse", "--git-common-dir"]))?;
    let objects = lfs_objects(work, &work.join(shared));
    if !objects.is_dir() {
        return Ok(Vec::new());
    }
    let pointers = pointer::among(
        git,
        &[
            &["ls-files", "--format=%(objectname)"],
            &["ls-tree", "-r", "--format=%(objectname)", "HEAD"],
            &[
                "rev-list",
                "--objects",
                "--no-object-names",
                "HEAD",
                "--not",
                "--remotes",
            ],
        ],
    )?;
    let here = pointers
        .into_iter()
        .map(|pointer| (pointer.object(&objects), pointer));
    Ok(here.filter(|(path, _)| path.is_file()).collect())
}

/// Write the bundle to `out`, a new file in a private scratch folder. What is
/// in `apart` travels on its own, so it stays out unless Git tracks it.
pub(crate) fn take(work: &Path, apart: &[String], out: &Path) -> Result<Taken> {
    let head = git(work, &["rev-parse", "--verify", "HEAD"]).map_err(|_| SnapshotError::Empty)?;
    let at = |name: &str| -> Result<PathBuf> {
        Ok(work.join(git(work, &["rev-parse", "--git-path", name])?))
    };
    for name in UNDER_WAY {
        if at(name)?.exists() {
            return Err(SnapshotError::UnderWay);
        }
    }
    let status = [
        "status",
        "--porcelain=v2",
        "-z",
        "--ignore-submodules=none",
        "--untracked-files=no",
    ];
    for entry in git(work, &status)?.split('\0') {
        // `1 <XY> S<commit><modified><untracked> <modes and ids> <path>`
        let fields: Vec<_> = entry.splitn(9, ' ').collect();
        // A stash that did not apply cleanly leaves files unmerged as well.
        if fields[0] == "u" {
            return Err(SnapshotError::UnderWay);
        }
        if let ["1", _, sub, .., path] = fields[..]
            && sub.starts_with('S')
            && sub.contains(['M', 'U'])
        {
            return Err(SnapshotError::Nested(path.into()));
        }
    }
    // Everything new goes into a repository of its own that borrows the
    // objects of the checkout.
    let bare = out.with_extension("git");
    let format = git(work, &["rev-parse", "--show-object-format"])?;
    fs::create_dir(&bare)?;
    let init = format!("--object-format={format}");
    git(&bare, &["init", "--quiet", "--bare", "--template=", &init])?;
    let objects = fs::canonicalize(at("objects")?)?;
    let borrowed = format!("{}\n", super::path(&objects)?);
    fs::write(bare.join("objects/info/alternates"), borrowed)?;
    let shallow = match fs::read_to_string(at("shallow")?) {
        Ok(list) => {
            fs::write(bare.join("shallow"), &list)?;
            list.lines().map(Into::into).collect()
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error.into()),
    };

    // A copied index keeps `add` from reading unchanged files again.
    let index = out.with_extension("index");
    let original = at("index")?;
    match fs::copy(&original, &index) {
        // Git reads a file again that changed as late as the index did, so the
        // copy must not look newer.
        Ok(_) => fs::File::options()
            .write(true)
            .open(&index)?
            .set_modified(fs::metadata(&original)?.modified()?)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let indexed = |args: &[&str]| {
        let mut command = command(work);
        command
            .env("GIT_INDEX_FILE", &index)
            .env("GIT_OBJECT_DIRECTORY", bare.join("objects"))
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &objects)
            .args(args);
        command
    };
    let staged = |args: &[&str]| text(indexed(args));
    let index_tree = staged(&["write-tree"])?;
    show_hidden(work, indexed)?;
    // Before the index takes up the files as they are now.
    let large = large(work, indexed)?;
    let mut add = vec!["-c".to_owned(), "advice.addEmbeddedRepo=false".into()];
    if let Some(rules) = ignore_rules(work) {
        add.extend([
            "-c".into(),
            format!("core.excludesFile={}", super::path(&rules)?),
        ]);
    }
    let named = |kind: &[&str]| -> Result<Vec<String>> {
        if apart.is_empty() {
            return Ok(Vec::new());
        }
        let mut list = add.clone();
        list.extend(["ls-files", "-z"].iter().chain(kind).map(|&arg| arg.into()));
        list.push("--".into());
        list.extend(apart.iter().map(|name| format!(":(top,literal){name}")));
        let list = staged(&list.iter().map(String::as_str).collect::<Vec<_>>())?;
        let names = list.split('\0').filter(|name| !name.is_empty());
        Ok(names.map(Into::into).collect())
    };
    let held = named(&["--cached"])?;
    // Git refuses to leave out what it ignores anyway.
    let out_of_it = named(&["--others", "--exclude-standard"])?;
    add.extend(["add", "--all", "--", ":/"].map(Into::into));
    add.extend(
        out_of_it
            .iter()
            .map(|name| format!(":(top,exclude,literal){name}")),
    );
    staged(&add.iter().map(String::as_str).collect::<Vec<_>>())?;
    let added = staged(&[
        "diff",
        "--cached",
        "--raw",
        "-z",
        "--no-renames",
        "--diff-filter=A",
        "HEAD",
    ])?;
    let mut fields = added.split('\0');
    while let (Some(change), Some(path)) = (fields.next(), fields.next()) {
        if change.starts_with(":000000 160000") {
            return Err(SnapshotError::Nested(path.into()));
        }
    }
    let tree = staged(&["write-tree"])?;
    let pointers = pointer::find(indexed)?;
    let clean = git(work, &["rev-parse", "HEAD^{tree}"])?;
    let commit = |tree: &str, parents: &[&str]| {
        let parents = parents.iter().flat_map(|parent| ["-p", parent]);
        let args = ["commit-tree", tree, "-m", "Uncommitted work"];
        git(&bare, &args.into_iter().chain(parents).collect::<Vec<_>>())
    };
    // Like a stash: the files, with the index as a second parent if it differs
    // from the last commit.
    let uncommitted = if index_tree != clean {
        let index = commit(&index_tree, &[&head])?;
        Some(commit(&tree, &[&head, &index])?)
    } else if tree != clean {
        Some(commit(&tree, &[&head])?)
    } else {
        None
    };
    git(&bare, &["update-ref", "refs/heads/head", &head])?;
    if let Some(commit) = &uncommitted {
        git(&bare, &["update-ref", "refs/heads/uncommitted", commit])?;
    }
    git(
        &bare,
        &[
            "bundle",
            "create",
            "--quiet",
            super::path(out)?,
            "--branches",
        ],
    )?;
    fs::remove_dir_all(&bare)?;
    Ok(Taken {
        branch: git(work, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok(),
        head,
        uncommitted,
        shallow,
        held,
        pointers,
        large,
    })
}

/// Make the checkout in `work`, which must not exist.
pub(crate) fn restore(bundle: &Path, code: &Code, work: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    fs::DirBuilder::new().mode(0o700).create(work)?;
    let format = if code.head.len() == 64 {
        "--object-format=sha256"
    } else {
        "--object-format=sha1"
    };
    git(
        work,
        &[
            "init",
            "--quiet",
            "--initial-branch=main",
            "--template=",
            format,
        ],
    )?;
    if !code.shallow.is_empty() {
        let list: String = code.shallow.iter().map(|id| format!("{id}\n")).collect();
        fs::write(work.join(".git/shallow"), list)?;
    }
    git(
        work,
        &[
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            super::path(bundle)?,
            "refs/heads/*:refs/psyche/*",
        ],
    )?;
    let commit = |name: &str| git(work, &["rev-parse", "--verify", "--quiet", name]).ok();
    if commit("refs/psyche/head").as_ref() != Some(&code.head)
        || commit("refs/psyche/uncommitted") != code.uncommitted
        || (code.uncommitted.is_some()
            && commit("refs/psyche/uncommitted^").as_ref() != Some(&code.head))
    {
        return Err(SnapshotError::Mismatch);
    }
    match &code.branch {
        Some(branch) => {
            git(work, &["check-ref-format", "--branch", branch])?;
            git(work, &["checkout", "--quiet", "-B", branch, &code.head])?;
        }
        None => {
            git(work, &["checkout", "--quiet", "--detach", &code.head])?;
        }
    }
    if let Some(from) = &code.uncommitted {
        let from = format!("--source={from}");
        git(work, &["restore", &from, "--worktree", "--", ":/"])?;
        if commit("refs/psyche/uncommitted^2").is_some() {
            git(work, &["read-tree", "refs/psyche/uncommitted^2"])?;
        }
        git(work, &["update-ref", "-d", "refs/psyche/uncommitted"])?;
    }
    git(work, &["update-ref", "-d", "refs/psyche/head"])?;
    Ok(())
}
