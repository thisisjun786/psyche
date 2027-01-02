// SPDX-License-Identifier: AGPL-3.0-only
//! Who uses the browser of a profile folder.
//!
//! Chromium runs once for each folder. Everybody who launches it there shares that one, also
//! from other processes, and the last one to leave ends it. The system releases a file lock with
//! its process, so one that was killed counts no longer, and the browser it left behind is found
//! again by the address in the folder.
use psys_surface::Error;
use std::{
    fs::{self, File, TryLockError},
    io,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::{Instant, sleep};

/// Held while a browser is looked for, started or ended.
const TURN: &str = "psyche-turn.lock";
/// Held together by everybody who uses the browser.
const USERS: &str = "psyche-users.lock";
/// The address of the browser that was started here. Only that one is ever ended.
const STARTED: &str = "psyche-browser";
/// Where Chromium itself writes its port.
const PORT: &str = "DevToolsActivePort";
/// Longer than one start and one end of a browser.
const PATIENCE: Duration = Duration::from_secs(60);

fn failed(error: io::Error) -> Error {
    Error::Refused(format!("the browser's profile folder: {error}"))
}

fn lock_file(folder: &Path, name: &str) -> Result<File, Error> {
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    options.open(folder.join(name)).map_err(failed)
}

/// `None` while somebody else holds it.
fn held(taken: Result<(), TryLockError>) -> Result<Option<()>, Error> {
    match taken {
        Ok(()) => Ok(Some(())),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(failed(error)),
    }
}

/// The right to start or end the browser of a folder, until it is dropped.
pub struct Turn(#[expect(dead_code, reason = "its lock ends with it")] File);

/// One user of the browser of a folder.
pub struct Seat {
    folder: PathBuf,
    users: File,
}

impl Seat {
    /// Take part, with the turn to look for the browser or start it.
    pub async fn take(folder: PathBuf) -> Result<(Self, Turn), Error> {
        create(&folder).map_err(failed)?;
        let turn = turn(&folder).await?;
        let users = lock_file(&folder, USERS)?;
        // Only somebody with the turn ever holds it alone.
        held(users.try_lock_shared())?.ok_or(Error::Late)?;
        Ok((Self { folder, users }, turn))
    }

    /// Where a browser of this folder may listen, and whether it was started by a launch.
    pub fn addresses(&self) -> Vec<(String, bool)> {
        let read = |name| fs::read_to_string(self.folder.join(name)).ok();
        let started = read(STARTED).map(|address| (address.trim().to_owned(), true));
        let port = read(PORT).and_then(|text| {
            let (port, path) = text.split_once('\n')?;
            let port: u16 = port.trim().parse().ok()?;
            Some((format!("ws://127.0.0.1:{port}{}", path.trim()), false))
        });
        started.into_iter().chain(port).collect()
    }

    pub fn started(&self, address: &str) -> Result<(), Error> {
        fs::write(self.folder.join(STARTED), address).map_err(failed)
    }

    /// Stop taking part. With the turn, nobody can have come since, if this says that
    /// nobody else is left.
    pub async fn leave(self) -> Result<Left, Error> {
        let turn = turn(&self.folder).await?;
        self.left(turn)
    }

    /// The same without waiting. Whoever has the turn is about to use the browser.
    pub fn leave_now(self) -> Option<Left> {
        let file = lock_file(&self.folder, TURN).ok()?;
        held(file.try_lock()).ok()??;
        self.left(Turn(file)).ok()
    }

    fn left(self, turn: Turn) -> Result<Left, Error> {
        self.users.unlock().map_err(failed)?;
        let last = held(self.users.try_lock())?.is_some();
        // Let go again, or the next one would count this as a user.
        self.users.unlock().map_err(failed)?;
        Ok(Left {
            last,
            folder: self.folder,
            _turn: turn,
        })
    }
}

/// After the last use of a browser, and before anybody can start the next one.
pub struct Left {
    /// Nobody else uses it.
    pub last: bool,
    folder: PathBuf,
    _turn: Turn,
}

impl Left {
    /// Chromium holds its folder until it has written everything.
    pub async fn released(&self, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        let held = ["SingletonLock", "lockfile"].map(|name| self.folder.join(name));
        while held.iter().any(|path| path.symlink_metadata().is_ok()) {
            if Instant::now() >= end {
                return false;
            }
            sleep(Duration::from_millis(50)).await;
        }
        true
    }
}

async fn turn(folder: &Path) -> Result<Turn, Error> {
    let file = lock_file(folder, TURN)?;
    let end = Instant::now() + PATIENCE;
    while held(file.try_lock())?.is_none() {
        if Instant::now() >= end {
            return Err(Error::Late);
        }
        sleep(Duration::from_millis(50)).await;
    }
    Ok(Turn(file))
}

/// It will hold sign-ins, so it is for this account only, as Chromium makes it.
fn create(folder: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_the_last_of_several_users_may_end_the_browser() {
        let folder = tempfile::tempdir().unwrap();
        let take = || Seat::take(folder.path().join("new"));
        let (first, turn) = take().await.unwrap();
        drop(turn);
        let (second, turn) = take().await.unwrap();
        // Somebody is about to use the browser.
        assert!(first.leave_now().is_none());
        drop(turn);
        let (third, turn) = take().await.unwrap();
        drop(turn);
        assert!(!third.leave().await.unwrap().last);
        let left = second.leave_now().unwrap();
        assert!(left.last);
        drop(left);
        let (again, turn) = take().await.unwrap();
        drop(turn);
        assert!(again.leave().await.unwrap().last);
    }

    #[tokio::test]
    async fn a_browser_is_found_by_what_it_or_its_start_wrote() {
        let folder = tempfile::tempdir().unwrap();
        let (seat, _turn) = Seat::take(folder.path().into()).await.unwrap();
        assert!(seat.addresses().is_empty());
        fs::write(folder.path().join(PORT), "4711\n/devtools/browser/a").unwrap();
        let other = ("ws://127.0.0.1:4711/devtools/browser/a".to_owned(), false);
        assert_eq!(seat.addresses(), std::slice::from_ref(&other));
        seat.started("ws://127.0.0.1:1/b").unwrap();
        assert_eq!(
            seat.addresses(),
            [("ws://127.0.0.1:1/b".into(), true), other]
        );
    }
}
