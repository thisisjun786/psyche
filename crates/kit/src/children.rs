// SPDX-License-Identifier: AGPL-3.0-only
//! Bind each child to a private worker. Recovery uses the original directory
//! identity even after the process that accepted the grant has died.
use crate::boundary::Workspace;
use crate::copies::{Copies, Place};
use crate::hands::{self, Coding};
use psys_outlets::BoxFuture;
use psys_outlets::media::Reads;
use psys_outlets::model::{
    Affinity, Answering, Block, Diagnostic, Model, ModelError, Receipt, Request, Wire,
};
use psys_outlets::store::StoreError;
/// The worker contract any core shares: the request, its modes and the result.
pub use psys_runtime::{
    ChildConnection, ChildConnections, ChildModel, WorkerAct, WorkerMode, WorkerModel,
    WorkerReceipt, WorkerSpec, WorkerUsage,
};
use psys_runtime::{ChildHands, Error};
use psys_session_journal::tools::{Effect, Gone, Identity, Pending, Reopened, Survivors, Tools};
use psys_session_journal::{Begun, Sessions};
use psys_tools::{Access, Hands};
use psys_types::{Call, Cancel, ChildGrant, Kind, SessionKey};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Every worker this session started, in start order, with its summary, usage
/// and tool results. Reading takes no writer, so it also works while they run.
/// Pass `worker.name` to `Live::stop_child` to stop one of them.
///
/// # Errors
///
/// Fails if the parent's journal or a worker's existing journal is unreadable.
pub fn receipts(db: &Sessions, parent: &SessionKey) -> Result<Vec<WorkerReceipt>, StoreError> {
    let items = db.entries(parent)?.items;
    let known: std::collections::HashSet<_> = db.keys(&parent.owner)?.into_iter().collect();
    WorkerReceipt::started(&items)
        .map(|(seq, start)| {
            // A parent can stop before the worker's own session opens.
            let worker = if known.contains(&start.child) {
                db.entries(&start.child)?.items
            } else {
                Vec::new()
            };
            Ok(WorkerReceipt::read(&items, (seq, start), &worker))
        })
        .collect()
}

/// The runtime records a generic refusal. Explain the next step to the
/// child on every replay, leaving the recorded outcome and parent intact.
pub struct ChildGuidance<M> {
    pub gateway: Arc<M>,
    pub parent: SessionKey,
}

const DENIED: &str = "Permission denied.";

fn denied(block: &Block) -> bool {
    matches!(block, Block::Result { error: true, text, .. } if text == DENIED)
}

/// What a delegated task reads in place of a plain refusal.
pub fn guide(request: &mut Request) {
    let blocks = request.messages.iter_mut().flat_map(|m| &mut m.blocks);
    for block in blocks.filter(|block| denied(block)) {
        if let Block::Result { text, .. } = block {
            guide_result(text);
        }
    }
}

/// The same for the words of one failed result. Others stay as they are.
pub fn guide_result(text: &mut String) {
    if text == DENIED {
        text.push_str(" The parent must perform this action. Report it to the parent.");
    }
}

impl<M: Model> Model for ChildGuidance<M> {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.wire_after(request, None)
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        if !matches!(&request.affinity, Affinity::Session(key) if key != &self.parent) {
            return self.gateway.wire_after(request, prior);
        }
        let blocks = request.messages.iter().flat_map(|message| &message.blocks);
        if !blocks.into_iter().any(denied) {
            return self.gateway.wire_after(request, prior);
        }
        let mut child = request.clone();
        guide(&mut child);
        self.gateway.wire_after(&child, prior)
    }

    fn reads(&self, model: &str) -> Reads {
        self.gateway.reads(model)
    }

    fn diagnostic(&self, error: &ModelError) -> Option<Diagnostic> {
        self.gateway.diagnostic(error)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        self.gateway.send(wire, cancel)
    }
}

fn identity(file: &File) -> io::Result<String> {
    let meta = file.metadata()?;
    if !meta.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    Ok(format!("{} {}\n", meta.dev(), meta.ino()))
}

fn same_directory(root: &Path, handle: &File) -> io::Result<bool> {
    Ok(root.canonicalize()? == root && identity(&File::open(root)?)? == identity(handle)?)
}

/// What the pin of a child says that works in a copy.
const COPY: &str = "copy\n";

fn pin_path(dir: &Path, key: &SessionKey) -> PathBuf {
    use sha2::{Digest, Sha256};
    let name = base16ct::lower::encode_string(&Sha256::digest(&key.name));
    dir.join("child-roots").join(name)
}

fn pin(dir: &Path, key: &SessionKey, root: &File) -> io::Result<()> {
    pin_as(dir, key, &identity(root)?)
}

fn pin_as(dir: &Path, key: &SessionKey, expected: &str) -> io::Result<()> {
    let folder = dir.join("child-roots");
    fs::create_dir_all(&folder)?;
    let path = pin_path(dir, key);
    match File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(mut f) => {
            f.write_all(expected.as_bytes())?;
            f.sync_all()?;
            File::open(folder)?.sync_all()
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if fs::read_to_string(path)? != expected {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Each child leaves alone what its parent must, even from a folder deeper
/// down. See [`hands::hands`] for `private`.
///
/// # Errors
///
/// Fails if a folder is unavailable.
pub fn factory(
    parent: &ChildGrant,
    dir: &Path,
    program: &Path,
    private: &[PathBuf],
    access: Access,
) -> io::Result<Arc<ChildHands>> {
    let program = program.to_owned();
    let private = private.to_vec();
    let dir = dir.canonicalize()?;
    let parent = parent.clone();
    let whole = match access {
        Access::Session => Some(Workspace::at(Path::new(&parent.folder))?),
        _ => None,
    };
    Ok(Arc::new(move |key, grant| {
        let invalid = || Error::Invalid("unavailable child directory");
        let root = PathBuf::from(&grant.folder);
        if !grant.is_subset_of(&parent) || root.canonicalize().map_err(|_| invalid())? != root {
            return Err(invalid());
        }
        let worker = hands::checked_worker(&program, &root, &dir).map_err(|_| invalid())?;
        let kept = hands::kept(Path::new(&parent.folder), &dir, &program, &private)
            .map_err(|_| invalid())?;
        let handle = File::open(&root).map_err(|_| invalid())?;
        if !same_directory(&root, &handle).map_err(|_| invalid())? {
            return Err(invalid());
        }
        pin(&dir, key, &handle).map_err(|_| invalid())?;
        #[cfg(target_os = "linux")]
        let cwd = {
            use std::os::fd::AsRawFd;
            PathBuf::from(format!("/proc/self/fd/{}", handle.as_raw_fd()))
        };
        #[cfg(not(target_os = "linux"))]
        let cwd = root.clone();
        let bare = || Hands::new(key.clone(), cwd.clone(), worker.clone()).with_kept(kept.clone());
        let (tools, wipes): (Arc<dyn Tools>, _) = match &whole {
            Some(whole) => {
                let own = Workspace::at(&root).map_err(|_| invalid())?;
                let wipes = Wipes {
                    whole: whole.clone(),
                    own,
                };
                (Arc::new(Coding::new(bare)), Some(wipes))
            }
            None => (Arc::new(hands::bound(bare(), access)), None),
        };
        Ok(Arc::new(Bound {
            tools,
            wipes,
            executable: worker,
            handle,
            root,
            dir: dir.clone(),
            program: program.clone(),
        }))
    }))
}

/// Like [`factory`], for a session whose children may try things out. While its
/// [plan](crate::hands::PlanMode::probe) asks for that, a new child that can change
/// anything works in one of the `copies`. Every other child is bound by `plain`.
///
/// # Errors
///
/// Fails if a folder is unavailable.
pub fn copying(
    plain: Arc<ChildHands>,
    dir: &Path,
    program: &Path,
    private: &[PathBuf],
    access: Access,
    copies: Copies,
) -> io::Result<Arc<ChildHands>> {
    let program = program.to_owned();
    let dir = dir.canonicalize()?;
    let private = private.to_vec();
    let mut skip = private.clone();
    skip.push(dir.clone());
    // A command may run anywhere. A file tool has no reason to leave the copy.
    let access = match access {
        Access::Confined => Access::Confined,
        Access::Session | Access::Full => Access::Session,
    };
    Ok(Arc::new(move |key, grant| {
        let pinned = match fs::read_to_string(pin_path(&dir, key)) {
            Ok(pinned) => Some(pinned),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return Err(Error::Invalid("unavailable child directory")),
        };
        let changes = || (grant.tools.iter()).any(|tool| hands::classify(tool) != Kind::Read);
        let copied = match &pinned {
            Some(pinned) => pinned == COPY,
            None => copies.wanted() && changes(),
        };
        if !copied {
            return plain(key, grant);
        }
        let invalid = |_| Error::Invalid("unavailable child directory");
        let folder = PathBuf::from(&grant.folder);
        let worker = program
            .canonicalize()
            .and_then(|worker| Ok((worker, folder.canonicalize()?)))
            .map_err(invalid)?
            .0;
        let kept = hands::kept(&folder, &dir, &program, &private)
            .map_err(|_| Error::Invalid("unavailable child directory"))?;
        pin_as(&dir, key, COPY).map_err(invalid)?;
        let place = Place {
            folder,
            worker,
            access,
            skip: skip.clone(),
            kept,
        };
        Ok(copies.bind(key.clone(), place, pinned.is_none()))
    }))
}

/// The gate judged the call from the parent's folder. The child may work
/// deeper, where the same words can name another place.
struct Wipes {
    whole: Workspace,
    own: Workspace,
}

impl Wipes {
    fn missed(&self, call: &Call) -> bool {
        self.own.crossing(call).is_some() && self.whole.crossing(call).is_none()
    }
}

struct Bound {
    tools: Arc<dyn Tools>,
    wipes: Option<Wipes>,
    executable: PathBuf,
    handle: File,
    root: PathBuf,
    dir: PathBuf,
    program: PathBuf,
}

impl Bound {
    fn valid(&self) -> io::Result<bool> {
        Ok(same_directory(&self.root, &self.handle)?
            && hands::checked_worker(&self.program, &self.root, &self.dir)
                .is_ok_and(|worker| worker == self.executable))
    }
}

impl Tools for Bound {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async move {
            if !hands::worker_tool(&begun.call().tool) || !matches!(self.valid(), Ok(true)) {
                return Err("child tool or directory unavailable".into());
            }
            if self.wipes.as_ref().is_some_and(|w| w.missed(begun.call())) {
                return Err("this command would wipe a home folder or the computer".into());
            }
            self.tools.launch(begun).await
        })
    }

    fn reopen<'a>(&'a self, id: &'a Identity) -> BoxFuture<'a, Reopened> {
        self.tools.reopen(id)
    }

    fn survivors<'a>(&'a self, id: &'a Identity) -> BoxFuture<'a, Survivors> {
        Box::pin(async move {
            // A child has no interactive session to manage a surviving job.
            // Stop only a verified launch, never a PID from the listing.
            if let Reopened::Alive(worker) = self.tools.reopen(id).await {
                worker.stop().await;
            }
            self.tools.survivors(id).await
        })
    }

    fn check<'a>(&'a self, gone: Gone<'a>) -> BoxFuture<'a, Effect> {
        self.tools.check(gone)
    }
}

#[test]
fn replacing_a_child_directory_breaks_live_and_reopened_bindings() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let root = dir.join("work");
    fs::create_dir(&root).unwrap();
    let key = crate::fixture::key("reader");
    let handle = File::open(&root).unwrap();
    pin(&dir, &key, &handle).unwrap();
    assert!(same_directory(&root, &handle).unwrap());
    pin(&dir, &key, &File::open(&root).unwrap()).unwrap();
    fs::rename(&root, dir.join("old")).unwrap();
    fs::create_dir(&root).unwrap();
    assert!(!same_directory(&root, &handle).unwrap());
    assert_eq!(
        pin(&dir, &key, &File::open(&root).unwrap())
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}
