// SPDX-License-Identifier: AGPL-3.0-only
//! Bind each child to a private worker. Recovery uses the original directory
//! identity even after the process that accepted the grant has died.
use crate::boundary::Workspace;
use crate::hands::{self, Coding};
use psys_outlets::BoxFuture;
use psys_runtime::{ChildHands, Error};
use psys_session_journal::Begun;
use psys_session_journal::tools::{Effect, Gone, Identity, Pending, Reopened, Survivors, Tools};
use psys_tools::{Access, Hands};
use psys_types::{Call, ChildGrant, SessionKey};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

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

fn pin(dir: &Path, key: &SessionKey, root: &File) -> io::Result<()> {
    use sha2::{Digest, Sha256};
    let folder = dir.join("child-roots");
    fs::create_dir_all(&folder)?;
    let path = folder.join(base16ct::lower::encode_string(&Sha256::digest(&key.name)));
    let expected = identity(root)?;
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
