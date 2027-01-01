// SPDX-License-Identifier: AGPL-3.0-only
//! What must survive a restart: the last update and each chat's session.
use super::route::Scope;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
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
    /// Where reports go that were promised outside Telegram.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    home: Option<String>,
    /// The chats whose answers are said aloud. All others get text.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    aloud: BTreeSet<String>,
}

/// What other programs can see of the gateway.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Standing {
    /// A chat is the home chat.
    pub home: bool,
    pub running: bool,
}

/// Look at the state folder of a gateway without holding it.
pub(crate) fn standing(folder: &Path) -> Standing {
    let saved = fs::read(folder.join("state.json")).ok();
    let saved = saved.and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok());
    let running = File::open(folder.join("lock")).is_ok_and(|lock| {
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockShared).is_err()
    });
    Standing {
        home: saved.is_some_and(|saved| saved.home.is_some()),
        running,
    }
}

/// How often a start tries the lock. Another program that only looks holds it
/// for a moment.
const TRIES: u32 = 10;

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
        let mut tries = 0;
        while rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive)
            .is_err()
        {
            tries += 1;
            if tries == TRIES {
                let cause = "another gateway is running with this PSYCHE_HOME";
                return Err(io::Error::other(cause));
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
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

    pub fn home(&self) -> Option<Scope> {
        self.saved.home.as_deref().and_then(Scope::named)
    }

    pub fn set_home(&mut self, scope: Scope) -> io::Result<()> {
        let before = self.saved.home.replace(scope.key());
        let saved = self.save();
        if saved.is_err() {
            self.saved.home = before;
        }
        saved
    }

    /// Whether answers in this chat are said aloud.
    pub fn aloud(&self, scope: Scope) -> bool {
        self.saved.aloud.contains(&scope.key())
    }

    pub fn set_aloud(&mut self, scope: Scope, on: bool) -> io::Result<()> {
        let before = self.saved.aloud.clone();
        if on {
            self.saved.aloud.insert(scope.key());
        } else {
            self.saved.aloud.remove(&scope.key());
        }
        let saved = self.save();
        if saved.is_err() {
            self.saved.aloud = before;
        }
        saved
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
        assert_eq!(state.home(), None);
        let (home, running) = (false, true);
        assert_eq!(standing(&folder), Standing { home, running });
        state.set_home(Scope::Topic(-2, 3)).unwrap();
        for (scope, on) in [(1, true), (2, true), (2, false)] {
            state.set_aloud(Scope::Private(scope), on).unwrap();
        }
        drop(state);
        let (home, running) = (true, false);
        assert_eq!(standing(&folder), Standing { home, running });

        let mut state = State::open(&folder).unwrap();
        state.serve(7);
        assert_eq!(state.offset(), Some(42));
        assert_eq!(state.home(), Some(Scope::Topic(-2, 3)));
        let aloud = [1, 2, 3].map(|chat| state.aloud(Scope::Private(chat)));
        assert_eq!(aloud, [true, false, false]);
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
