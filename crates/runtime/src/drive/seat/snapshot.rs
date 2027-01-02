// SPDX-License-Identifier: AGPL-3.0-only
use super::{State, Unsure};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(super) struct Snapshot(PathBuf);

fn unsure(error: impl std::fmt::Display) -> Unsure {
    Unsure(error.to_string())
}

const RETRY: Duration = Duration::from_millis(10);

// A concurrent spawn can inherit the open file until exec. Closing our handle
// alone would leave the lock held while another test advances its paused clock.
#[derive(Debug)]
struct SnapshotLock(File);

impl Drop for SnapshotLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// One bounded attempt to lock the snapshot. Keep the lock inode stable
/// across replacement of the data inode.
struct Queue {
    file: File,
    deadline: Instant,
}

impl Queue {
    fn join(path: &Path) -> Result<Self, Unsure> {
        Ok(Self {
            file: File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path.with_added_extension("lock"))
                .map_err(unsure)?,
            // A stopped peer can keep this inode locked indefinitely. Match the
            // PostgreSQL seat's lock budget and never read around a busy writer.
            deadline: Instant::now() + Duration::from_secs(3),
        })
    }

    fn try_lock(&mut self) -> Result<bool, Unsure> {
        match self.file.try_lock() {
            Ok(()) => Ok(true),
            Err(fs::TryLockError::Error(error)) => Err(unsure(error)),
            Err(fs::TryLockError::WouldBlock) if Instant::now() >= self.deadline => {
                Err(Unsure(super::FileSeat::LOCK_TIMEOUT.into()))
            }
            Err(fs::TryLockError::WouldBlock) => Ok(false),
        }
    }
}

/// Wait before the next attempt. Without a Tokio runtime there is no timer to
/// wake the caller, so sleep briefly, then yield so it can still drop the wait.
async fn pause() {
    if tokio::runtime::Handle::try_current().is_ok() {
        tokio::time::sleep(RETRY).await;
    } else {
        std::thread::sleep(RETRY);
        tokio::task::yield_now().await;
    }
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

    fn lock(&self) -> Result<SnapshotLock, Unsure> {
        let mut queue = Queue::join(&self.0)?;
        while !queue.try_lock()? {
            std::thread::sleep(RETRY);
        }
        Ok(SnapshotLock(queue.file))
    }

    // The caller can drop this wait, for example on a person's stop. Nothing
    // is read or written before the lock is held.
    async fn acquire(&self) -> Result<SnapshotLock, Unsure> {
        let mut queue = Queue::join(&self.0)?;
        while !queue.try_lock()? {
            pause().await;
        }
        Ok(SnapshotLock(queue.file))
    }

    fn load(&self) -> Result<State, Unsure> {
        let mut state: State =
            serde_json::from_slice(&fs::read(&self.0).map_err(unsure)?).map_err(unsure)?;
        state.upgrade();
        Ok(state)
    }

    pub(super) async fn read(&self) -> Result<State, Unsure> {
        let _lock = self.acquire().await?;
        self.load()
    }

    pub(super) fn read_blocking(&self) -> Result<State, Unsure> {
        let _lock = self.lock()?;
        self.load()
    }

    pub(super) async fn update<T>(
        &self,
        change: impl FnOnce(&mut State) -> Result<T, Unsure>,
    ) -> Result<T, Unsure> {
        self.update_if(|_| true, change).await
    }

    pub(super) async fn update_if<T>(
        &self,
        publish: impl FnOnce(&T) -> bool,
        change: impl FnOnce(&mut State) -> Result<T, Unsure>,
    ) -> Result<T, Unsure> {
        let _lock = self.acquire().await?;
        self.apply(publish, change)
    }

    pub(super) fn update_blocking<T>(
        &self,
        change: impl FnOnce(&mut State) -> Result<T, Unsure>,
    ) -> Result<T, Unsure> {
        let _lock = self.lock()?;
        self.apply(|_| true, change)
    }

    fn apply<T>(
        &self,
        publish: impl FnOnce(&T) -> bool,
        change: impl FnOnce(&mut State) -> Result<T, Unsure>,
    ) -> Result<T, Unsure> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::seat_test::block;
    use std::{
        pin::pin,
        task::{Context, Waker},
    };

    fn held() -> (tempfile::TempDir, Snapshot, SnapshotLock) {
        let dir = tempfile::tempdir().unwrap();
        let file = Snapshot::open(&dir.path().join("seat")).unwrap();
        let lock = file.lock().unwrap();
        (dir, file, lock)
    }

    #[cfg(unix)]
    #[test]
    fn a_handle_inherited_during_spawn_does_not_extend_a_finished_write() {
        let (_dir, file, lock) = held();
        // Like a concurrent spawn between fork and exec, keep the same open file alive.
        let _inherited = lock.0.try_clone().unwrap();
        drop(lock);
        assert!(Queue::join(&file.0).unwrap().try_lock().unwrap());
    }

    #[test]
    fn a_wait_without_tokio_ends_when_the_lock_is_free() {
        let (_dir, file, lock) = held();
        let mut wait = pin!(file.acquire());
        let mut cx = Context::from_waker(Waker::noop());
        assert!(wait.as_mut().poll(&mut cx).is_pending());
        drop(lock);
        block(wait).unwrap();
    }

    #[test]
    fn a_wait_without_tokio_can_be_dropped() {
        let (_dir, file, lock) = held();
        {
            let mut write = pin!(file.update(|state| {
                state.fence += 1;
                Ok(())
            }));
            let mut cx = Context::from_waker(Waker::noop());
            assert!(write.as_mut().poll(&mut cx).is_pending());
        }
        drop(lock);
        assert_eq!(block(file.read()).unwrap().fence, 0);
    }

    #[test]
    fn a_wait_without_tokio_keeps_its_deadline() {
        let (_dir, file, _lock) = held();
        let error = block(file.acquire()).unwrap_err();
        assert_eq!(error.0, super::super::FileSeat::LOCK_TIMEOUT);
    }

    /// The paused clock advances only while the thread is idle. A wait that
    /// blocked or spun would reach the storage deadline before this stop.
    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_a_wait_inside_tokio() {
        let (_dir, file, _lock) = held();
        tokio::select! {
            result = file.acquire() => panic!("the wait was not stopped: {result:?}"),
            () = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    }
}
