// SPDX-License-Identifier: MIT
use super::{State, Unsure};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(super) struct Snapshot(PathBuf);

fn unsure(error: impl std::fmt::Display) -> Unsure {
    Unsure(error.to_string())
}

impl Snapshot {
    pub(super) fn has_state(path: &Path) -> Result<bool, Unsure> {
        let file = Self(std::path::absolute(path).map_err(unsure)?);
        if let Some(parent) = file.0.parent()
            && !parent.try_exists().map_err(unsure)?
        {
            return Ok(false);
        }
        let _lock = file.lock()?;
        match fs::read(&file.0) {
            Ok(bytes) => Ok(serde_json::from_slice::<State>(&bytes)
                .map_err(unsure)?
                .has_state()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(unsure(e)),
        }
    }

    pub(super) fn open(path: &Path) -> Result<Self, Unsure> {
        let file = Self(std::path::absolute(path).map_err(unsure)?);
        let _lock = file.lock()?;
        // The lock excludes any active publisher. Even a partial old stage
        // can contain a complete body. Never promote it to the live file.
        match fs::remove_file(file.0.with_added_extension("pending")) {
            Ok(()) => file.sync_parent()?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(unsure(e)),
        }
        match fs::read(&file.0) {
            Ok(bytes) => {
                let mut state = serde_json::from_slice::<State>(&bytes).map_err(unsure)?;
                if state.erase_fallen() {
                    state.upgrade();
                    file.publish(&state)?;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => file.publish(&State::default())?,
            Err(e) => return Err(unsure(e)),
        }
        Ok(file)
    }

    // Keep the lock inode stable across replacement of the data inode.
    fn lock(&self) -> Result<File, Unsure> {
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.0.with_added_extension("lock"))
            .map_err(unsure)?;
        // A stopped peer can keep this inode locked indefinitely. Match the
        // PostgreSQL seat's lock budget and never read around a busy writer.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(fs::TryLockError::Error(error)) => return Err(unsure(error)),
                Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() >= deadline => {
                    return Err(Unsure(super::FileSeat::LOCK_TIMEOUT.into()));
                }
                Err(fs::TryLockError::WouldBlock) => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
    }

    fn load(&self) -> Result<State, Unsure> {
        let mut state: State =
            serde_json::from_slice(&fs::read(&self.0).map_err(unsure)?).map_err(unsure)?;
        state.upgrade();
        Ok(state)
    }

    pub(super) fn read(&self) -> Result<State, Unsure> {
        let _lock = self.lock()?;
        self.load()
    }

    pub(super) fn update<T>(
        &self,
        change: impl FnOnce(&mut State) -> Result<T, Unsure>,
    ) -> Result<T, Unsure> {
        self.update_if(|_| true, change)
    }

    pub(super) fn update_if<T>(
        &self,
        publish: impl FnOnce(&T) -> bool,
        change: impl FnOnce(&mut State) -> Result<T, Unsure>,
    ) -> Result<T, Unsure> {
        let _lock = self.lock()?;
        let mut state = self.load()?;
        let result = change(&mut state)?;
        if publish(&result) {
            self.publish(&state)?;
        }
        Ok(result)
    }

    fn publish(&self, state: &State) -> Result<(), Unsure> {
        let stage = self.0.with_added_extension("pending");
        let bytes = serde_json::to_vec(state).map_err(unsure)?;
        // A crash may leave a partial stage. Never read or promote it on open.
        let mut file = File::create(&stage).map_err(unsure)?;
        file.write_all(&bytes).map_err(unsure)?;
        file.sync_all().map_err(unsure)?;
        fs::rename(stage, &self.0).map_err(unsure)?;
        self.sync_parent()
    }

    fn sync_parent(&self) -> Result<(), Unsure> {
        #[cfg(unix)]
        File::open(self.0.parent().ok_or_else(|| unsure("missing parent"))?)
            .and_then(|dir| dir.sync_all())
            .map_err(unsure)?;
        Ok(())
    }
}
