// SPDX-License-Identifier: AGPL-3.0-only
//! One bounded look at a working folder. It writes nothing and starts nothing
//! but Git. Anything slow, large or unreadable gives `None`.
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime},
};

/// Two of these fit in the time the host waits for a note. Tests check what is
/// seen, not how fast a loaded machine starts Git.
const LIMIT: Duration = Duration::from_millis(if cfg!(test) { 30_000 } else { 600 });
const MAX_FILES: usize = 5_000;
const MAX_OUTPUT: u64 = 1 << 20;
/// Build output and dependencies outside a repository, where nothing ignores them.
const GENERATED: [&str; 4] = ["node_modules", "target", "venv", "__pycache__"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    /// Listed for its time and size alone. Nothing says whether it is finished.
    Plain,
    Untracked,
    Conflict,
    Tracked {
        staged: bool,
        unstaged: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub state: State,
    /// Git's modes and object names. A staged version can change while the
    /// file itself does not. Empty for a file Git does not track.
    pub index: String,
    /// Time and size, or `None` once the file is gone.
    pub stamp: Option<(SystemTime, u64)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Repository {
    /// `None` on a detached HEAD.
    pub branch: Option<String>,
    /// `None` before the first commit.
    pub commit: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u64,
    pub behind: u64,
    pub stashes: u64,
    /// A merge, rebase or the like that waits to be finished.
    pub underway: Option<&'static str>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Work {
    pub repository: Option<Repository>,
    /// In a repository only what differs from the last commit. Paths are
    /// relative to the working folder.
    pub files: BTreeMap<String, Entry>,
}

impl Work {
    /// Names this state of the work in the folder. Fetching or stashing is no
    /// change to it, so neither moves the name.
    pub fn id(&self) -> String {
        let place = self
            .repository
            .as_ref()
            .map(|r| (&r.branch, &r.commit, r.underway));
        let state = format!("{:?}", (place, &self.files));
        base16ct::lower::encode_string(&Sha256::digest(state)[..6])
    }
}

pub(super) fn look(folder: &Path) -> Option<Work> {
    let until = Instant::now() + LIMIT;
    let folder = folder.canonicalize().ok()?;
    // A walk through a home directory is slow and can raise privacy prompts.
    let home = env::var_os("HOME").and_then(|home| Path::new(&home).canonicalize().ok());
    if home.is_some_and(|home| home.starts_with(&folder)) {
        return None;
    }
    match checkout(&folder) {
        Some((root, git)) => match status(
            &Checkout {
                folder: &folder,
                root: &root,
                git: &git,
            },
            until,
        )? {
            Status::Work(work) => Some(work),
            Status::Outside => plain(&folder, until),
        },
        None => plain(&folder, until),
    }
}

fn checkout(folder: &Path) -> Option<(PathBuf, PathBuf)> {
    for root in folder.ancestors() {
        let marker = root.join(".git");
        let Ok(meta) = fs::symlink_metadata(&marker) else {
            continue;
        };
        if meta.is_dir() {
            return Some((root.into(), marker));
        }
        if !meta.is_file() || meta.len() > 8192 {
            return None;
        }
        // The folder's contents are not trusted to name another repository.
        // A linked worktree is known to its repository, so ask for that link.
        let text = fs::read_to_string(&marker).ok()?;
        let git = root.join(text.trim().strip_prefix("gitdir: ")?);
        let git = git.canonicalize().ok()?;
        let back = fs::read_to_string(git.join("gitdir")).ok()?;
        let back = git.join(back.trim()).canonicalize().ok()?;
        return (back == marker).then(|| (root.into(), git));
    }
    None
}

/// Never a program from the project itself. On macOS `/usr/bin/git` opens an
/// installer window without the developer tools, so use the tools directly.
fn program(root: &Path) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| {
            if cfg!(target_os = "macos") && dir == Path::new("/usr/bin") {
                vec![
                    "/Library/Developer/CommandLineTools/usr/bin/git".into(),
                    "/Applications/Xcode.app/Contents/Developer/usr/bin/git".into(),
                ]
            } else {
                vec![dir.join("git")]
            }
        })
        .filter_map(|git| git.canonicalize().ok())
        .find(|git| git.is_file() && !git.starts_with(root))
}

enum Status {
    Work(Work),
    /// The repository around this folder does not track it.
    Outside,
}

#[derive(Clone, Copy)]
struct Checkout<'a> {
    folder: &'a Path,
    root: &'a Path,
    git: &'a Path,
}

/// Runs one read-only Git command from the working folder.
fn run(checkout: &Checkout<'_>, args: &[&str], until: Instant) -> Option<Vec<u8>> {
    let Checkout { folder, root, git } = *checkout;
    // A repository's own settings can name programs to run, such as filters,
    // and a confined agent can write those settings. A limit of zero new
    // processes stops them all. It does not hold for root, so root goes without.
    if rustix::process::geteuid().is_root() && !cfg!(test) {
        return None;
    }
    let mut command = Command::new("/bin/sh");
    command
        // bash and zsh spell the limit -u, dash -p.
        .args([
            "-c",
            "{ ulimit -u 0 2>/dev/null || ulimit -p 0; } && exec \"$@\"",
            "sh",
        ])
        .arg(program(root)?)
        .args(["--no-optional-locks", "--literal-pathspecs"])
        .args(["-c", "core.fsmonitor=false"])
        .args(["-c", "core.hooksPath=/dev/null"])
        // Linux counts threads as processes.
        .args(["-c", "core.preloadIndex=false", "-c", "index.threads=1"])
        .arg("--git-dir")
        .arg(git)
        .arg("--work-tree")
        .arg(root)
        .args(args)
        .current_dir(folder)
        .env_clear()
        .env("LC_ALL", "C")
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for name in ["HOME", "XDG_CONFIG_HOME"] {
        if let Some(value) = env::var_os(name) {
            command.env(name, value);
        }
    }
    output(command, until)
}

fn status(checkout: &Checkout<'_>, until: Instant) -> Option<Status> {
    let Checkout { folder, root, git } = *checkout;
    let args = [
        "status",
        "--porcelain=v2",
        "-z",
        "--branch",
        "--show-stash",
        "--untracked-files=normal",
        "--ignore-submodules=all",
        "--no-renames",
        "--",
        ".",
    ];
    let output = run(checkout, &args, until)?;
    let (mut repository, listed) = parse(&output, folder.strip_prefix(root).ok()?)?;
    let Some(listed) = listed else {
        return Some(Status::Outside);
    };
    let listed = expand(checkout, listed, until)?;
    let mut files = BTreeMap::new();
    for (path, state, index) in listed {
        if Instant::now() >= until || files.len() >= MAX_FILES {
            return None;
        }
        let stamp = stamp(&folder.join(&path));
        let entry = Entry {
            state,
            index,
            stamp,
        };
        files.insert(path, entry);
    }
    repository.underway = [
        ("MERGE_HEAD", "merge"),
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("BISECT_LOG", "bisect"),
    ]
    .into_iter()
    .find_map(|(file, name)| git.join(file).exists().then_some(name));
    Some(Status::Work(Work {
        repository: Some(repository),
        files,
    }))
}

/// Git names a new directory alone, whose time says nothing about an edit to a
/// file inside. List those files. Generated directories stay one name.
fn expand(checkout: &Checkout<'_>, listed: Listed, until: Instant) -> Option<Listed> {
    let (dirs, mut files): (Listed, Listed) = listed.into_iter().partition(|(path, state, _)| {
        let name = path.strip_suffix('/').map(|path| path.rsplit('/').next());
        *state == State::Untracked
            && name.is_some_and(|name| name.is_none_or(|name| !GENERATED.contains(&name)))
    });
    if dirs.is_empty() {
        return Some(files);
    }
    let mut args = vec!["ls-files", "--others", "--exclude-standard", "-z", "--"];
    args.extend(dirs.iter().map(|(path, ..)| path.as_str()));
    let output = run(checkout, &args, until)?;
    let found = output
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty());
    files.extend(found.map(|path| {
        (
            String::from_utf8_lossy(path).into(),
            State::Untracked,
            String::new(),
        )
    }));
    Some(files)
}

fn output(mut command: Command, until: Instant) -> Option<Vec<u8>> {
    let mut child = command.spawn().ok()?;
    let pipe = child.stdout.take()?;
    let reader = std::thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        pipe.take(MAX_OUTPUT + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let ended = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < until && reader.is_ok() => {
                std::thread::sleep(Duration::from_millis(2));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let bytes = reader.ok()?.join().ok()?.ok()?;
    (ended && bytes.len() as u64 <= MAX_OUTPUT).then_some(bytes)
}

/// Path, state and what `Entry::index` keeps.
type Listed = Vec<(String, State, String)>;

/// Reads `git status --porcelain=v2 -z`, or gives `None` for any other format.
/// Without a list, the folder itself is untracked.
fn parse(output: &[u8], folder: &Path) -> Option<(Repository, Option<Listed>)> {
    let mut repository = Repository::default();
    let mut files = Some(vec![]);
    for record in output.split(|byte| *byte == 0).filter(|r| !r.is_empty()) {
        let record = String::from_utf8_lossy(record);
        let (kind, rest) = record.split_once(' ')?;
        // The path comes last and may hold spaces.
        let (path, state) = match kind {
            "#" => {
                let (name, value) = rest.split_once(' ')?;
                match name {
                    "branch.oid" => {
                        repository.commit = (value != "(initial)").then(|| value.into());
                    }
                    "branch.head" => {
                        repository.branch = (value != "(detached)").then(|| value.into());
                    }
                    "branch.upstream" => repository.upstream = Some(value.into()),
                    "branch.ab" => {
                        let (ahead, behind) = value.split_once(' ')?;
                        repository.ahead = ahead.strip_prefix('+')?.parse().ok()?;
                        repository.behind = behind.strip_prefix('-')?.parse().ok()?;
                    }
                    "stash" => repository.stashes = value.parse().ok()?,
                    _ => {}
                }
                continue;
            }
            "1" => {
                let mut codes = rest.chars().map(|code| code != '.');
                let state = State::Tracked {
                    staged: codes.next()?,
                    unstaged: codes.next()?,
                };
                (rest.splitn(8, ' ').nth(7)?, state)
            }
            "u" => (rest.splitn(10, ' ').nth(9)?, State::Conflict),
            "?" => (rest, State::Untracked),
            _ => return None,
        };
        let index = rest.strip_suffix(path)?;
        match Path::new(path).strip_prefix(folder) {
            Ok(inside) if !inside.as_os_str().is_empty() => {
                let slash = if path.ends_with('/') { "/" } else { "" };
                let path = format!("{}{slash}", inside.to_string_lossy());
                if let Some(files) = &mut files {
                    files.push((path, state, index.trim_end().into()));
                }
            }
            // The folder itself, or one above it, is what is untracked.
            _ => files = None,
        }
    }
    Some((repository, files))
}

fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = fs::symlink_metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

fn plain(folder: &Path, until: Instant) -> Option<Work> {
    let mut work = Work::default();
    let mut dirs = vec![folder.to_owned()];
    let mut seen = 0;
    while let Some(dir) = dirs.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) if dir != folder => continue,
            Err(_) => return None,
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_FILES || Instant::now() >= until {
                return None;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if name.starts_with('.') || kind.is_symlink() {
                continue;
            }
            let path = entry.path();
            if kind.is_dir() {
                if !GENERATED.contains(&&*name) {
                    dirs.push(path);
                }
                continue;
            }
            let state = State::Plain;
            let stamp = stamp(&path);
            let path = path.strip_prefix(folder).ok()?.to_string_lossy().into();
            let index = String::new();
            work.files.insert(
                path,
                Entry {
                    state,
                    index,
                    stamp,
                },
            );
        }
    }
    Some(work)
}
