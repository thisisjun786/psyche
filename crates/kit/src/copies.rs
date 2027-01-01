// SPDX-License-Identifier: AGPL-3.0-only
//! Disposable copies for children that try things out. A door that checks reads
//! the original and changes nothing in it. Its child may run commands and change
//! files, and it does so in a [slot](crate::slots) that holds a copy of the folder.
//! The copy goes with the session.
//!
//! A child stays with its copy. Once that is gone its tools refuse to run, because
//! the child still believes that whatever it changes is thrown away.
use crate::hands::{self, PlanMode};
use crate::slots::{Slot, Slots};
use psys_outlets::BoxFuture;
use psys_outlets::envelope::Reach;
use psys_session_journal::Begun;
use psys_session_journal::tools::{Effect, Gone, Identity, Pending, Reopened, Survivors, Tools};
use psys_tools::{Access, Hands, Kept};
use psys_types::{Call, SessionKey};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::OnceCell;

/// One session starts no more children than this that work in a copy.
const MAX: u32 = 64;
const MAX_FILES: u64 = 300_000;
const MAX_BYTES: u64 = 4 << 30;

/// The copies of one session. Clones share them, and the last one removes them.
#[derive(Clone)]
pub struct Copies(Arc<Inner>);

struct Inner {
    /// The folder for the copies of every session, and the one of this session.
    home: PathBuf,
    own: PathBuf,
    plan: PlanMode,
    slots: Mutex<Option<Slots>>,
    live: Mutex<BTreeMap<String, Arc<Cell>>>,
}

type Cell = OnceCell<Result<Copy, String>>;

struct Copy {
    tools: Arc<dyn Tools>,
    /// Ends what the child started and removes the files.
    _slot: Slot,
}

impl Copies {
    /// Keep the copies of session `name` in a folder below `home`. Nothing is
    /// made before a child needs it. While `plan` probes, a new child that can
    /// change anything gets a copy.
    #[must_use]
    pub fn new(home: PathBuf, name: &str, plan: PlanMode) -> Self {
        use sha2::{Digest, Sha256};
        let name = base16ct::lower::encode_string(&Sha256::digest(name));
        Self(Arc::new(Inner {
            own: home.join(&name[..32]),
            home,
            plan,
            slots: Mutex::default(),
            live: Mutex::default(),
        }))
    }

    pub(crate) fn wanted(&self) -> bool {
        self.0.plan.reach() == Reach::Probe
    }

    /// The tools of `child`. `fresh` tells a child that starts now from one that
    /// had a copy before.
    pub(crate) fn bind(&self, child: SessionKey, place: Place, fresh: bool) -> Arc<dyn Tools> {
        self.0.plan.in_copy(&child);
        let mut live = self.0.live.lock().unwrap_or_else(PoisonError::into_inner);
        let cell = match live.get(&child.name) {
            Some(cell) => cell.clone(),
            None if fresh => {
                let cell = Arc::new(Cell::new());
                live.insert(child.name.clone(), cell.clone());
                cell
            }
            None => Arc::new(Cell::new_with(Some(Err(
                "It went when the session closed. Start a new child".into(),
            )))),
        };
        // It only looks after programs of an earlier process.
        let past = Hands::new(child.clone(), place.folder.clone(), place.worker.clone());
        Arc::new(InCopy {
            inner: Arc::downgrade(&self.0),
            cell,
            past: hands::bound(past, Access::Session),
            child,
            place,
        })
    }
}

impl Inner {
    fn make(&self, child: &SessionKey, place: &Place) -> Result<Copy, String> {
        let slot = {
            let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            if slots.is_none() {
                self.sweep();
                *slots = Some(
                    Slots::throwaway(&self.own, MAX)
                        .map_err(|e| e.to_string())?
                        .0,
                );
            }
            let slots = slots.as_ref().expect("opened above");
            slots.acquire(&child.name).map_err(|e| e.to_string())?
        };
        let mut skip = place.skip.clone();
        skip.push(self.home.clone());
        let work = slot.work().canonicalize().map_err(|e| e.to_string())?;
        let folder = Filling::new(skip).fill(&place.folder, &work)?;
        // The child finds the original through a link or the objects that the
        // copy borrows, so the system holds its commands.
        let own = work.parent().unwrap_or(&work);
        let kept = (place.kept.clone())
            .freezing(&originals(&place.folder), own)
            .map_err(|e| e.to_string())?;
        let hands = Hands::new(child.clone(), folder, place.worker.clone())
            .with_kept(kept)
            .with_environment(slot.environment());
        Ok(Copy {
            tools: Arc::new(hands::bound(hands, place.access)),
            _slot: slot,
        })
    }

    /// Remove what sessions left that ended without closing. One that still runs
    /// holds its folder.
    fn sweep(&self) {
        for entry in fs::read_dir(&self.home).into_iter().flatten().flatten() {
            let path = entry.path();
            if path != self.own && Slots::throwaway(&path, MAX).is_ok() {
                let _ = fs::remove_dir_all(path);
            }
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.live
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let slots = self.slots.get_mut().unwrap_or_else(PoisonError::into_inner);
        if slots.take().is_some() {
            let _ = fs::remove_dir_all(&self.own);
        }
    }
}

/// What a copy is made of and how it is worked on.
pub(crate) struct Place {
    /// The original, as the child's grant names it.
    pub folder: PathBuf,
    pub worker: PathBuf,
    pub access: Access,
    /// Folders of the host that no copy holds.
    pub skip: Vec<PathBuf>,
    /// What no child reaches while the folder holds it.
    pub kept: Kept,
}

struct InCopy {
    /// The session ends its copies without waiting for every binding.
    inner: std::sync::Weak<Inner>,
    cell: Arc<Cell>,
    past: Hands,
    child: SessionKey,
    place: Place,
}

impl InCopy {
    async fn copy(&self) -> Result<&Copy, String> {
        let make = || async {
            let inner = self.inner.upgrade().ok_or("The session is closing")?;
            let (child, place) = (self.child.clone(), self.place.again());
            tokio::task::spawn_blocking(move || inner.make(&child, &place))
                .await
                .map_err(|e| e.to_string())?
        };
        let made = self.cell.get_or_init(make).await;
        made.as_ref().map_err(|why| {
            format!("There is no disposable copy: {why}. Report what needs one as undecided.")
        })
    }
}

impl Place {
    fn again(&self) -> Self {
        Self {
            folder: self.folder.clone(),
            worker: self.worker.clone(),
            access: self.access,
            skip: self.skip.clone(),
            kept: self.kept.clone(),
        }
    }

    /// Whether the call names the original. The system keeps a shell from changing
    /// it anyway, and this tells the model why.
    fn named(&self, call: &Call) -> bool {
        let field = if call.tool == "shell" {
            "command"
        } else {
            "path"
        };
        let args: serde_json::Value = serde_json::from_str(&call.args).unwrap_or_default();
        let (Some(text), Some(folder)) = (args[field].as_str(), self.folder.to_str()) else {
            return false;
        };
        let goes_on = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
        folder.len() > 1
            && text
                .match_indices(folder)
                .any(|(at, _)| !text[at + folder.len()..].starts_with(goes_on))
    }
}

impl Tools for InCopy {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async move {
            if !hands::worker_tool(&begun.call().tool) {
                return Err("child tool unavailable".into());
            }
            let copy = self.copy().await?;
            if self.place.named(begun.call()) {
                return Err(
                    "You work in a disposable copy. This names the original folder. \
                    Use paths relative to your own folder."
                        .into(),
                );
            }
            copy.tools.launch(begun).await
        })
    }

    fn reopen<'a>(&'a self, id: &'a Identity) -> BoxFuture<'a, Reopened> {
        self.past.reopen(id)
    }

    fn survivors<'a>(&'a self, id: &'a Identity) -> BoxFuture<'a, Survivors> {
        Box::pin(async move {
            // As for any child, a job of an earlier process has nobody left.
            if let Reopened::Alive(worker) = self.past.reopen(id).await {
                worker.stop().await;
            }
            self.past.survivors(id).await
        })
    }

    fn check<'a>(&'a self, gone: Gone<'a>) -> BoxFuture<'a, Effect> {
        self.past.check(gone)
    }
}

/// Fills one copy and counts what it takes.
struct Filling {
    skip: Vec<PathBuf>,
    files: u64,
    bytes: u64,
}

impl Filling {
    fn new(skip: Vec<PathBuf>) -> Self {
        // A folder that is not there has nothing to leave out.
        let skip = skip.iter().filter_map(|path| path.canonicalize().ok());
        Self {
            skip: skip.collect(),
            files: 0,
            bytes: 0,
        }
    }

    /// Copy `from` into the empty folder `to`. Returns where the same folder is
    /// now. In a repository the copy has its history, its index and every file
    /// that Git does not ignore. Any other folder is copied whole.
    fn fill(&mut self, from: &Path, to: &Path) -> Result<PathBuf, String> {
        if let Some((top, listed)) = clone(from, to) {
            for path in listed.split(|b| *b == 0).filter(|path| !path.is_empty()) {
                let path = Path::new(OsStr::from_bytes(path));
                self.copy(&top.join(path), &to.join(path), (&top, to))?;
            }
            let inside = to.join(from.strip_prefix(&top).unwrap_or(Path::new("")));
            if inside.is_dir() {
                return Ok(inside);
            }
            // Git ignores the folder, or nothing is in it.
            self.copy(from, &inside, (&top, to))?;
            return Ok(inside);
        }
        for entry in fs::read_dir(from).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            self.copy(&entry.path(), &to.join(entry.file_name()), (from, to))?;
        }
        Ok(to.into())
    }

    fn copy(&mut self, from: &Path, to: &Path, whole: (&Path, &Path)) -> Result<(), String> {
        let failed = |e: io::Error| format!("{}: {e}", from.display());
        let meta = match from.symlink_metadata() {
            Ok(meta) => meta,
            // The index can list a file that was deleted.
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(failed(e)),
        };
        if self.skip.iter().any(|skip| from.starts_with(skip)) {
            return Ok(());
        }
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(failed)?;
        }
        if meta.is_dir() {
            fs::create_dir_all(to).map_err(failed)?;
            for entry in fs::read_dir(from).map_err(failed)? {
                let entry = entry.map_err(failed)?;
                // This file of a worktree or submodule leads back to the original.
                let linked = entry.file_name() == ".git" && entry.path().is_file();
                if !linked {
                    self.copy(&entry.path(), &to.join(entry.file_name()), whole)?;
                }
            }
        } else if meta.is_symlink() {
            let target = from.read_link().map_err(failed)?;
            let target = match target.strip_prefix(whole.0) {
                Ok(inside) => whole.1.join(inside),
                Err(_) => target,
            };
            symlink(target, to).map_err(failed)?;
        } else if meta.is_file() {
            self.files += 1;
            self.bytes = self.bytes.saturating_add(meta.len());
            if self.files > MAX_FILES || self.bytes > MAX_BYTES {
                return Err("the folder is too large to copy".into());
            }
            match fs::copy(from, to) {
                // What the person may not read, the child does not need.
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {}
                copied => drop(copied.map_err(failed)?),
            }
        }
        Ok(())
    }
}

fn git(folder: &Path, args: &[&OsStr]) -> Option<Vec<u8>> {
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
        .args(["-c", "core.fsmonitor=false"])
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

fn words<'a>(args: &'a [&'a str]) -> Vec<&'a OsStr> {
    args.iter().map(OsStr::new).collect()
}

fn line(output: Vec<u8>) -> PathBuf {
    let text = output.strip_suffix(b"\n").unwrap_or(&output);
    OsString::from_vec(text.to_vec()).into()
}

/// The folder and the repository around it, also one that a worktree belongs to.
fn originals(folder: &Path) -> Vec<PathBuf> {
    let mut found = vec![folder.to_owned()];
    for what in ["--show-toplevel", "--git-common-dir"] {
        found.extend(git(folder, &words(&["rev-parse", what])).map(|path| folder.join(line(path))));
    }
    found
}

/// A repository that borrows the objects of the one around `from`. Returns the
/// top of the original and the names of its files. None leaves `to` empty.
fn clone(from: &Path, to: &Path) -> Option<(PathBuf, Vec<u8>)> {
    let top = line(git(from, &words(&["rev-parse", "--show-toplevel"]))?)
        .canonicalize()
        .ok()?;
    let whole = words(&[
        "ls-files",
        "-z",
        "-co",
        "--exclude-standard",
        "--deduplicate",
    ]);
    let listed = git(&top, &whole)?;
    let index = top.join(line(git(
        &top,
        &words(&["rev-parse", "--git-path", "index"]),
    )?));
    let mut clone = words(&["clone", "--quiet", "--shared", "--no-checkout", "--"]);
    clone.extend([top.as_os_str(), to.as_os_str()]);
    let made = git(&top, &clone).is_some()
        // A push from the copy must not reach the original.
        && git(to, &words(&["config", "--remove-section", "remote.origin"])).is_some();
    if !made {
        let _ = fs::remove_dir_all(to.join(".git"));
        return None;
    }
    let copied = !index.exists() || fs::copy(index, to.join(".git/index")).is_ok();
    // An index that leans on another file of the original cannot be read here.
    if !copied || git(to, &words(&["ls-files"])).is_none() {
        let _ = fs::remove_file(to.join(".git/index"));
        let _ = git(to, &words(&["read-tree", "HEAD"]));
    }
    Some((top, listed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(folder: &Path, args: &[&str]) -> String {
        String::from_utf8(git(folder, &words(args)).expect("git")).unwrap()
    }

    fn repository(folder: &Path) {
        fs::create_dir_all(folder.join("src")).unwrap();
        fs::write(folder.join("src/main.rs"), "one\n").unwrap();
        fs::write(folder.join("staged"), "one\n").unwrap();
        fs::write(folder.join("gone"), "one\n").unwrap();
        fs::write(folder.join(".gitignore"), "target\n").unwrap();
        run(folder, &["init", "-q", "-b", "main"]);
        run(folder, &["add", "."]);
        let name = ["-c", "user.name=a", "-c", "user.email=a@example.com"];
        run(folder, &[&name[..], &["commit", "-qm", "one"]].concat());
    }

    /// Every file with what it holds, without Git's own.
    fn contents(folder: &Path) -> BTreeMap<PathBuf, String> {
        let mut found = BTreeMap::new();
        let mut open = vec![folder.to_owned()];
        while let Some(at) = open.pop() {
            for entry in fs::read_dir(at).unwrap().map(Result::unwrap) {
                let path = entry.path();
                if entry.file_type().unwrap().is_dir() {
                    open.extend((entry.file_name() != ".git").then_some(path));
                } else {
                    let name = path.strip_prefix(folder).unwrap().to_owned();
                    found.insert(name, fs::read_to_string(&path).unwrap_or_default());
                }
            }
        }
        found
    }

    #[test]
    fn a_copy_of_a_repository_has_its_state_and_no_way_back() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let from = root.join("work");
        repository(&from);
        // A linked worktree is an ordinary place to work in.
        run(&from, &["worktree", "add", "-q", "-b", "side", "../side"]);
        fs::create_dir(from.join("target")).unwrap();
        fs::write(from.join("target/large"), "built").unwrap();
        for (name, from) in [("a", &from), ("b", &root.join("side"))] {
            fs::write(from.join("src/main.rs"), "two\n").unwrap();
            fs::write(from.join("staged"), "two\n").unwrap();
            run(from, &["add", "staged"]);
            fs::remove_file(from.join("gone")).unwrap();
            fs::write(from.join("new"), "new\n").unwrap();
            symlink(from.join("staged"), from.join("link")).unwrap();
            let before = (contents(from), run(from, &["status", "--porcelain"]));

            let to = root.join(name);
            fs::create_dir(&to).unwrap();
            let inside = Filling::new(vec![]).fill(&from.join("src"), &to).unwrap();
            assert_eq!(inside, to.join("src"));
            assert_eq!(run(&to, &["status", "--porcelain"]), before.1);
            assert_eq!(run(&to, &["log", "--format=%s"]), "one\n");
            assert!(!to.join("target").exists());
            assert!(run(&to, &["remote"]).is_empty());

            // Writing through a link, committing and resetting stay in the copy.
            fs::write(to.join("link"), "three\n").unwrap();
            assert_eq!(fs::read_to_string(to.join("staged")).unwrap(), "three\n");
            run(&to, &["reset", "-q", "--hard"]);
            assert_eq!(contents(from), before.0);
            assert_eq!(run(from, &["status", "--porcelain"]), before.1);
        }
    }

    #[test]
    fn a_plain_folder_is_copied_whole_except_for_what_the_host_keeps() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let (from, to) = (root.join("work"), root.join("copy"));
        for folder in ["a/b", "private"] {
            fs::create_dir_all(from.join(folder)).unwrap();
        }
        fs::create_dir(&to).unwrap();
        fs::write(from.join("a/b/c"), "text").unwrap();
        fs::write(from.join("private/journal"), "secret").unwrap();
        symlink("a/b/c", from.join("link")).unwrap();
        let mut filling = Filling::new(vec![from.join("private"), root.join("absent")]);
        assert_eq!(filling.fill(&from, &to).unwrap(), to);
        let names: Vec<_> = contents(&to).into_keys().collect();
        assert_eq!(names, [Path::new("a/b/c"), Path::new("link")]);

        fs::remove_dir_all(&to).unwrap();
        fs::create_dir(&to).unwrap();
        filling.files = MAX_FILES;
        let refused = filling.fill(&from, &to).unwrap_err();
        assert_eq!(refused, "the folder is too large to copy");
    }

    #[test]
    fn a_call_that_names_the_original_is_told_apart() {
        let place = Place {
            folder: "/work/app".into(),
            worker: "/bin/worker".into(),
            access: Access::Session,
            skip: vec![],
            kept: Kept::default(),
        };
        let named = |tool: &str, args: serde_json::Value| {
            let act = psys_types::Act {
                id: 1,
                rev: 1,
                kind: psys_types::Kind::Outward,
            };
            place.named(&Call {
                act,
                tool: tool.into(),
                args: args.to_string(),
            })
        };
        let shell = |command: &str| named("shell", serde_json::json!({"command": command}));
        assert!(shell("cd /work/app && make"));
        assert!(shell("rm '/work/app/a'"));
        assert!(!shell("cd /work/app-two && ls"));
        assert!(!shell("cargo test"));
        let write = |path: &str| serde_json::json!({"path": path, "content": "see /work/app"});
        assert!(named("write", write("/work/app/a")));
        assert!(!named("write", write("notes")));
    }
}
