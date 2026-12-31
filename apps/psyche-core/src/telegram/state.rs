// SPDX-License-Identifier: AGPL-3.0-only
//! What must survive a restart: the last update and each chat's session.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Telegram keeps updates for a day. After a quiet week it can also start
/// numbering anew, so an old number must not hide new updates.
const OFFSET_LASTS_MS: u64 = 2 * 24 * 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    pub session: String,
    /// The folder the session works on.
    pub folder: PathBuf,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    /// Update numbers belong to one bot.
    bot: i64,
    last_update_id: Option<i64>,
    last_update_ms: u64,
    sessions: BTreeMap<String, Route>,
}

pub struct State {
    path: PathBuf,
    saved: Saved,
    /// Two gateways would take each other's messages.
    _lock: File,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |now| now.as_millis() as u64)
}

impl State {
    /// # Errors
    /// Fails if another gateway holds the folder or the file is unreadable.
    pub fn open(folder: &Path) -> io::Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(folder.join("lock"))?;
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive)
            .map_err(|_| io::Error::other("another gateway is running with this PSYCHE_HOME"))?;
        let path = folder.join("state.json");
        let saved = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| io::Error::other("cannot read telegram/state.json"))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Saved::default(),
            Err(error) => return Err(error),
        };
        Ok(Self {
            path,
            saved,
            _lock: lock,
        })
    }

    /// Replace the file in one step.
    fn save(&self) -> io::Result<()> {
        let folder = self.path.parent().unwrap_or(Path::new("."));
        let mut file = tempfile::NamedTempFile::new_in(folder)?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        serde_json::to_writer_pretty(&mut file, &self.saved)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist(&self.path)?;
        Ok(())
    }

    /// Update numbers of another bot mean nothing here.
    pub fn serve(&mut self, bot: i64) {
        if self.saved.bot != bot {
            self.saved.bot = bot;
            self.saved.last_update_id = None;
        }
    }

    /// The first update still wanted.
    pub fn offset(&self) -> Option<i64> {
        let fresh = now_ms().saturating_sub(self.saved.last_update_ms) < OFFSET_LASTS_MS;
        self.saved
            .last_update_id
            .filter(|_| fresh)
            .map(|last| last + 1)
    }

    /// Record an update before acting on it. A crash can then lose one
    /// message, but no restart repeats an action.
    pub fn received(&mut self, update: i64) -> io::Result<()> {
        let before = (self.saved.last_update_id, self.saved.last_update_ms);
        self.saved.last_update_id = Some(update);
        self.saved.last_update_ms = now_ms();
        let saved = self.save();
        if saved.is_err() {
            (self.saved.last_update_id, self.saved.last_update_ms) = before;
        }
        saved
    }

    pub fn route(&self, scope: &str) -> Option<Route> {
        self.saved.sessions.get(scope).cloned()
    }

    pub fn set_route(&mut self, scope: String, route: Route) -> io::Result<()> {
        self.saved.sessions.insert(scope, route);
        self.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restart_keeps_sessions_and_the_last_update() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("telegram");
        let route = |id: &str| Route {
            session: id.into(),
            folder: "/work".into(),
        };
        let mut state = State::open(&folder).unwrap();
        assert!(State::open(&folder).is_err(), "one gateway at a time");
        state.serve(7);
        assert_eq!(state.offset(), None);
        state.received(41).unwrap();
        state.set_route("dm:1".into(), route("a")).unwrap();
        state.set_route("topic:-2:3".into(), route("b")).unwrap();
        drop(state);

        let mut state = State::open(&folder).unwrap();
        state.serve(7);
        assert_eq!(state.offset(), Some(42));
        assert_eq!(state.route("dm:1"), Some(route("a")));
        assert_eq!(state.route("topic:-2:3"), Some(route("b")));
        assert_eq!(state.route("topic:-2:4"), None);
        let mode = fs::metadata(folder.join("state.json")).unwrap();
        assert_eq!(mode.permissions().mode() & 0o777, 0o600);

        // Numbers from last week would hide what Telegram numbers anew.
        state.saved.last_update_ms -= OFFSET_LASTS_MS;
        assert_eq!(state.offset(), None);
        state.saved.last_update_ms = now_ms();
        state.serve(8);
        assert_eq!(state.offset(), None);
        assert_eq!(state.route("dm:1"), Some(route("a")));
    }

    #[test]
    fn a_damaged_file_is_reported_and_kept() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("state.json"), "{").unwrap();
        assert!(State::open(root.path()).is_err());
        assert_eq!(fs::read(root.path().join("state.json")).unwrap(), b"{");
    }
}
