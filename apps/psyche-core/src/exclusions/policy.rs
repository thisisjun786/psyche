// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::{Exclusions, Kinds};
use std::{
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    time::{Duration, Instant},
};

pub(crate) const PREVIOUS: &str = "kinds.previous";

impl Exclusions {
    // Serialize only sessions of this owner. A stalled peer cannot block
    // startup forever, and a timeout never permits reading around a writer.
    fn lock(&self) -> io::Result<File> {
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.folder.with_extension("lock"))?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match lock.try_lock() {
                Ok(()) => return Ok(lock),
                Err(fs::TryLockError::Error(error)) => return Err(error),
                Err(fs::TryLockError::WouldBlock) if Instant::now() >= deadline => {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                Err(fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    pub(super) fn load(&self, initialize: bool) -> io::Result<((File, File), Kinds)> {
        let root = File::open(self.folder.parent().unwrap())?;
        root.try_lock_shared()?;
        let lock = self.lock()?;
        let marker = self.folder.with_extension("initialized");
        let path = self.folder.join("kinds.json");
        match marker.symlink_metadata() {
            Ok(meta) if meta.is_file() => {}
            Err(e) if initialize && e.kind() == io::ErrorKind::NotFound => {
                self.initialize()?;
                File::create_new(marker)?.sync_all()?;
                File::open(self.folder.parent().unwrap())?.sync_all()?;
            }
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
        if !self.folder.symlink_metadata()?.is_dir() || !path.symlink_metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.reconcile()?;
        Ok(((root, lock), serde_json::from_slice(&fs::read(path)?)?))
    }

    // Publish a complete empty directory before the marker. After a crash
    // only that exact initial state can be adopted without the marker.
    fn initialize(&self) -> io::Result<()> {
        let root = self.folder.parent().unwrap();
        match self.folder.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {
                let path = self.folder.join("kinds.json");
                if !path.symlink_metadata()?.is_file() || fs::read(path)? != b"[]" {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let stage = tempfile::Builder::new()
                    .permissions(fs::Permissions::from_mode(0o700))
                    .tempdir_in(root)?;
                let mut file = File::create_new(stage.path().join("kinds.json"))?;
                file.write_all(b"[]")?;
                file.sync_all()?;
                File::open(stage.path())?.sync_all()?;
                fs::rename(stage.path(), &self.folder)?;
            }
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
        File::open(root)?.sync_all()
    }

    fn replace(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&self.folder)?;
        file.write_all(bytes)?;
        file.as_file().sync_all()?;
        file.persist(self.folder.join(name))?;
        File::open(&self.folder)?.sync_all()
    }

    // Only the ledger commits a change. Under the owner lock, recover either
    // side of the append before any reader sees the local replacement.
    fn reconcile(&self) -> io::Result<()> {
        let previous = self.folder.join(PREVIOUS);
        match previous.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Ok(meta) if meta.is_file() => {}
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
        let (log, owner) = self.recovery.as_ref().ok_or(io::ErrorKind::InvalidData)?;
        let rules = match log
            .ledger
            .exclusions_for(&log.seat, owner)
            .map_err(io::Error::other)?
        {
            Some(rules) => rules.into_bytes(),
            None => fs::read(&previous)?,
        };
        let checked = super::canonical_rules(&rules, &self.hidden)?;
        self.replace("kinds.json", checked.as_bytes())?;
        fs::remove_file(previous)?;
        File::open(&self.folder)?.sync_all()
    }

    pub(super) fn publish(&self, kinds: &Kinds) -> io::Result<()> {
        let rules = serde_json::to_string(kinds)?;
        let Some((log, owner)) = &self.recovery else {
            return self.replace("kinds.json", rules.as_bytes());
        };
        // The first change after enrollment may have no earlier ledger entry.
        // Keep its predecessor until both the file and the ledger are durable.
        self.replace(PREVIOUS, &fs::read(self.folder.join("kinds.json"))?)?;
        self.replace("kinds.json", rules.as_bytes())?;
        log.ledger
            .exclude(&log.seat, owner, &rules)
            .map_err(io::Error::other)?;
        // The change is committed. Do not report a failed release if only
        // cleanup failed. Any surviving marker is reconciled on the next load.
        let _ = fs::remove_file(self.folder.join(PREVIOUS));
        Ok(())
    }
}
