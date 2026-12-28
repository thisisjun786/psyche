// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::{Exclusions, Kinds};
use std::{
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    time::{Duration, Instant},
};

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

    pub(super) fn publish(&self, kinds: &Kinds) -> io::Result<()> {
        let rules = serde_json::to_string(kinds)?;
        let mut file = tempfile::NamedTempFile::new_in(&self.folder)?;
        file.write_all(rules.as_bytes())?;
        file.as_file().sync_all()?;
        // A successful change must survive restoration of an older backup.
        // Record only the owner digest and category names, never the input.
        if let Some((log, owner)) = &self.recovery {
            log.ledger
                .exclude(&log.seat, owner, &rules)
                .map_err(io::Error::other)?;
        }
        file.persist(self.folder.join("kinds.json"))?;
        File::open(&self.folder)?.sync_all()
    }
}
