// SPDX-License-Identifier: AGPL-3.0-only
//! The durable inbox, missing delivery receipts and each chat's session.
use crate::route::Scope;
use serde::{Deserialize, Serialize};
use serde_json::Value;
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

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Pending {
    update: Value,
    /// A crash after this point must never repeat an action.
    started: bool,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    /// Update numbers belong to one bot.
    bot: i64,
    last_update_id: Option<i64>,
    last_update_ms: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    inbox: BTreeMap<i64, Pending>,
    /// A send without a receipt, including a crash while the request was in flight.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    unconfirmed: BTreeSet<String>,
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
pub struct Standing {
    pub home: Option<Scope>,
    pub running: bool,
}

/// Look at the state folder of a gateway without holding it.
pub fn standing(folder: &Path) -> Standing {
    let saved = fs::read(folder.join("state.json")).ok();
    let saved = saved.and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok());
    let running = File::open(folder.join("lock")).is_ok_and(|lock| {
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockShared).is_err()
    });
    Standing {
        home: saved.and_then(|saved| Scope::named(saved.home.as_deref()?)),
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
                let cause = "another gateway is running with this folder";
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
        File::open(folder)?.sync_all()
    }

    /// Update numbers of another bot mean nothing here.
    pub fn serve(&mut self, bot: i64) {
        if self.saved.bot != bot {
            self.saved.bot = bot;
            self.saved.last_update_id = None;
            self.saved.inbox.clear();
            self.saved.unconfirmed.clear();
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

    /// Commit the batch and its offset together. Return inbox keys and updates in order.
    /// Only the wire offset follows Telegram when it starts numbering anew.
    pub fn received(&mut self, updates: Vec<Value>) -> io::Result<Vec<(i64, Value)>> {
        let offset = self.offset();
        let mut batch = BTreeMap::new();
        for update in updates {
            if let Some(id) = update["update_id"].as_i64()
                && offset.is_none_or(|next| id >= next)
            {
                batch.entry(id).or_insert(update);
            }
        }
        let Some(&last) = batch.keys().next_back() else {
            return Ok(Vec::new());
        };
        let before = (self.saved.last_update_id, self.saved.last_update_ms);
        self.saved.last_update_id = Some(last);
        self.saved.last_update_ms = now_ms();
        // An old job can still own its key when Telegram reuses its update_id.
        // Keep both jobs distinct and ordered, including across another restart.
        let mut entries = Vec::with_capacity(batch.len());
        for (id, update) in batch {
            let key = self
                .saved
                .inbox
                .last_key_value()
                .map_or(id, |(&previous, _)| id.max(previous + 1));
            self.saved.inbox.insert(
                key,
                Pending {
                    update: update.clone(),
                    started: false,
                },
            );
            entries.push((key, update));
        }
        if let Err(error) = self.save() {
            (self.saved.last_update_id, self.saved.last_update_ms) = before;
            for (id, _) in &entries {
                self.saved.inbox.remove(id);
            }
            return Err(error);
        }
        Ok(entries)
    }

    /// Only work that never started can be resumed without checking its effects.
    pub fn waiting(&self) -> Vec<(i64, Value)> {
        self.saved
            .inbox
            .iter()
            .filter(|(_, item)| !item.started)
            .map(|(&id, item)| (id, item.update.clone()))
            .collect()
    }

    /// Claim immediately before handling, never while dispatching to a queue.
    /// Claiming /new and removing the jobs it cancels must be one write.
    pub fn start(&mut self, id: i64, cancel: &[i64]) -> io::Result<bool> {
        let Some(item) = self.saved.inbox.get_mut(&id) else {
            return Ok(false);
        };
        if item.started {
            return Ok(false);
        }
        item.started = true;
        let cancelled: Vec<_> = cancel
            .iter()
            .filter_map(|other| self.saved.inbox.remove_entry(other))
            .collect();
        if let Err(error) = self.save() {
            self.saved.inbox.extend(cancelled);
            if let Some(item) = self.saved.inbox.get_mut(&id) {
                item.started = false;
            }
            return Err(error);
        }
        Ok(true)
    }

    pub fn complete(&mut self, id: i64) -> io::Result<()> {
        self.complete_many(&[id])
    }

    /// Finish a stop and the updates it cancelled in one write.
    pub fn complete_many(&mut self, ids: &[i64]) -> io::Result<()> {
        let removed: Vec<_> = ids
            .iter()
            .filter_map(|id| self.saved.inbox.remove_entry(id))
            .collect();
        if !removed.is_empty()
            && let Err(error) = self.save()
        {
            self.saved.inbox.extend(removed);
            return Err(error);
        }
        Ok(())
    }

    /// One ordered outbox owns this flag for each chat or topic.
    /// Return whether the flag changed.
    pub fn set_unconfirmed(&mut self, scope: Scope, on: bool) -> io::Result<bool> {
        let key = scope.key();
        let changed = if on {
            self.saved.unconfirmed.insert(key.clone())
        } else {
            self.saved.unconfirmed.remove(&key)
        };
        if changed && let Err(error) = self.save() {
            if on {
                self.saved.unconfirmed.remove(&key);
            } else {
                self.saved.unconfirmed.insert(key);
            }
            return Err(error);
        }
        Ok(changed)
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
        state
            .received(vec![serde_json::json!({"update_id": 41})])
            .unwrap();
        state.set_route("dm:1".into(), route("a")).unwrap();
        state.set_route("topic:-2:3".into(), route("b")).unwrap();
        assert_eq!(state.home(), None);
        let (home, running) = (None, true);
        assert_eq!(standing(&folder), Standing { home, running });
        state.set_home(Scope::Topic(-2, 3)).unwrap();
        for (scope, on) in [(1, true), (2, true), (2, false)] {
            state.set_aloud(Scope::Private(scope), on).unwrap();
        }
        drop(state);
        let (home, running) = (Some(Scope::Topic(-2, 3)), false);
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
    fn reused_update_numbers_do_not_hide_messages_or_replace_pending_work() {
        let root = tempfile::tempdir().unwrap();
        let mut state = State::open(root.path()).unwrap();
        let batch = |text| {
            (41..=42)
                .map(|id| serde_json::json!({"update_id":id,"message":text}))
                .collect()
        };
        state.received(batch("old")).unwrap();
        assert!(state.start(41, &[]).unwrap());
        state.saved.last_update_ms -= OFFSET_LASTS_MS;
        let new = state.received(batch("new")).unwrap();
        assert_eq!(new.len(), 2);
        assert!(state.received(batch("new")).unwrap().is_empty());
        state.complete(41).unwrap();
        drop(state);
        let state = State::open(root.path()).unwrap();
        assert_eq!(state.offset(), Some(43));
        let waiting = state.waiting();
        assert_eq!(waiting[0].1["message"], "old");
        assert_eq!(&waiting[1..], new);
        assert_eq!(new[0].1["update_id"], 41);
        assert_eq!(new[1].1["update_id"], 42);
    }

    #[test]
    fn only_unstarted_updates_survive_for_dispatch_at_every_crash_point() {
        for completed in 0..=3 {
            for started in completed..=3 {
                let root = tempfile::tempdir().unwrap();
                let mut state = State::open(root.path()).unwrap();
                state.serve(7);
                let batch = || {
                    [43, 42, 41, 42]
                        .map(|id| serde_json::json!({"update_id":id, "message": id}))
                        .to_vec()
                };
                assert_eq!(state.received(batch()).unwrap().len(), 3);
                for id in 41..41 + started {
                    assert!(state.start(id, &[]).unwrap());
                    if id < 41 + completed {
                        state.complete(id).unwrap();
                    }
                }
                drop(state);
                let mut state = State::open(root.path()).unwrap();
                state.serve(7);
                assert_eq!(state.offset(), Some(44));
                assert!(state.received(batch()).unwrap().is_empty());
                let ids: Vec<_> = state
                    .waiting()
                    .into_iter()
                    .map(|(id, update)| {
                        assert_eq!(update["message"], id);
                        id
                    })
                    .collect();
                assert_eq!(ids, (41 + started..44).collect::<Vec<_>>());
                for id in 41..41 + started {
                    assert!(!state.start(id, &[]).unwrap());
                }
                assert_eq!(state.saved.inbox.len() as i64, 3 - completed);
                state.serve(8);
                assert!(state.waiting().is_empty());
            }
        }
    }

    #[test]
    fn claiming_a_new_session_also_cancels_queued_work_across_a_crash() {
        let root = tempfile::tempdir().unwrap();
        let mut state = State::open(root.path()).unwrap();
        let batch = (41..=44)
            .map(|id| serde_json::json!({"update_id":id}))
            .collect();
        state.received(batch).unwrap();
        let path = state.path.clone();
        state.path = root.path().join("missing/state.json");
        assert!(state.start(43, &[41, 42]).is_err());
        assert_eq!(state.waiting().len(), 4);
        state.path = path;
        assert!(state.start(43, &[41, 42]).unwrap());
        drop(state);
        let state = State::open(root.path()).unwrap();
        assert_eq!(state.waiting(), [(44, serde_json::json!({"update_id":44}))]);
    }

    #[test]
    fn failed_writes_neither_acknowledge_nor_claim_work() {
        let root = tempfile::tempdir().unwrap();
        let mut state = State::open(root.path()).unwrap();
        let path = state.path.clone();
        let batch = || vec![serde_json::json!({"update_id":41})];
        state.path = root.path().join("missing/state.json");
        assert!(state.received(batch()).is_err());
        assert_eq!(state.offset(), None);
        assert!(state.waiting().is_empty());
        state.path = path;
        let pending = state.received(batch()).unwrap();
        state.path = root.path().join("missing/state.json");
        assert!(state.start(41, &[]).is_err());
        assert_eq!(state.waiting(), pending);
    }

    #[test]
    fn only_the_same_bot_and_topic_get_a_missing_receipt() {
        let root = tempfile::tempdir().unwrap();
        let mut state = State::open(root.path()).unwrap();
        let topic = Scope::Topic(-7, 3);
        state.serve(7);
        assert!(state.set_unconfirmed(topic, true).unwrap());
        drop(state);
        let mut state = State::open(root.path()).unwrap();
        state.serve(7);
        assert!(!state.set_unconfirmed(Scope::Topic(-7, 4), false).unwrap());
        assert!(state.set_unconfirmed(topic, false).unwrap());
        assert!(!state.set_unconfirmed(topic, false).unwrap());
        assert!(state.set_unconfirmed(topic, true).unwrap());
        state.serve(8);
        assert!(!state.set_unconfirmed(topic, false).unwrap());
    }

    #[test]
    fn a_damaged_file_is_reported_and_kept() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("state.json"), "{").unwrap();
        assert!(State::open(root.path()).is_err());
        assert_eq!(fs::read(root.path().join("state.json")).unwrap(), b"{");
    }
}
