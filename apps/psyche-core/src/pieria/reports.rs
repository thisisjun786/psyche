// SPDX-License-Identifier: AGPL-3.0-only
//! Promised reports on their way. The room in the commit seat says what was
//! promised. The shared clock says when it is due, also for a program that has no
//! conversation open, and the delivery ledger lets each report out once.
use crate::{
    live::Wall,
    pieria::contacts::hand,
    program::Failure,
    protocol::{Arrives, Event},
    session::Input,
};
use psys_backend::{
    Error,
    channel::{Channels, Outbound, Place, Sends},
    clock::{Clock, Misfire, Plan, When},
    delivery::{Deliveries, Delivery, Found, Receipt, Sent, State},
};
use psys_behavior::{
    contacts::{Promised, Room, Shown},
    promise::Kind,
};
use psys_ledger_pg::LedgerAttempts;
use psys_model::Clock as _;
use psys_outlets::{
    BoxFuture,
    commit::Unsure,
    delivery::{Attempts, Stage, Standing},
};
use psys_session_journal::Sessions;
use psys_types::{At, Owner, SessionKey};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{DirBuilder, File, TryLockError},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, PoisonError, mpsc::SyncSender},
};

/// The gateway of a messenger names the chat of a session in this variable.
pub(crate) const ORIGIN: &str = "PSYCHE_ORIGIN";
/// The screen of an open conversation under its name in the ledger.
const SCREEN: &str = "screen";
/// Look again this soon for a report that someone else delivers.
pub(super) const ELSEWHERE_MS: u64 = 15_000;
/// A screen answers within moments. After this its program has ended.
pub(super) const SCREEN_MS: u64 = 60_000;
/// What the ID of every report starts with. `psyche mail` keeps its own in the same
/// store, under other names.
const REPORT: &str = "report-";
/// How long the ID of an ended report stays taken.
const KEPT_MS: u64 = 90 * 24 * 60 * 60_000;

fn hash(text: &str) -> String {
    base16ct::lower::encode_string(&Sha256::digest(text.as_bytes()))
}

/// What went out, in the recovery ledger. A restored session folder comes without
/// the store of reports, while its room can still hold a promise that was kept.
struct Outside {
    name: String,
    ledger: OnceLock<LedgerAttempts>,
}

impl Outside {
    /// Another program can hold the ledger for a moment, so a failure here is not
    /// the last word. Until it opens, no report goes out.
    fn ledger(&self) -> Result<&LedgerAttempts, Unsure> {
        if let Some(ledger) = self.ledger.get() {
            return Ok(ledger);
        }
        let chosen = crate::database::chosen();
        let ledger = match chosen.and_then(|value| crate::seat::recovery(value.is_some())) {
            Ok(Some(ledger)) => ledger,
            Ok(None) => return Err(Unsure("no recovery ledger is configured".into())),
            Err(Failure(_, cause)) => return Err(Unsure(cause)),
        };
        Ok(self
            .ledger
            .get_or_init(|| LedgerAttempts::new(ledger, &*self.name)))
    }
}

/// A report is the same one wherever it goes, and its letter only names the place.
/// After a restore that can be another place, so the ledger keeps none for it.
fn is_report(id: &str) -> bool {
    id.starts_with(REPORT)
}

impl Attempts for Outside {
    fn content<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<String>, Unsure>> {
        Box::pin(async move {
            if is_report(id) {
                return Ok(None);
            }
            self.ledger()?.content(id).await
        })
    }
    fn name<'a>(&'a self, id: &'a str, content: &'a str) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move {
            if is_report(id) {
                return Ok(());
            }
            self.ledger()?.name(id, content).await
        })
    }
    fn standing<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<Standing>, Unsure>> {
        Box::pin(async move { self.ledger()?.standing(id).await })
    }
    fn begin<'a>(&'a self, id: &'a str, attempt: u32) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move { self.ledger()?.begin(id, attempt).await })
    }
    fn record<'a>(
        &'a self,
        id: &'a str,
        attempt: u32,
        stage: Stage,
    ) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move { self.ledger()?.record(id, attempt, stage).await })
    }
}

pub(crate) mod book;
use book::Book;

/// The clock and the ledger for the reports of one person.
pub(crate) struct Mail {
    pub store: Book,
}

impl Mail {
    pub fn at(sessions: &Path, owner: &Owner) -> Self {
        let name = Self::name(owner);
        let store = Book::at(sessions, &name);
        let configured = ["PSYCHE_RECOVERY", "PSYCHE_RECOVERY_DIR"]
            .iter()
            .any(|name| std::env::var_os(name).is_some());
        if !configured {
            return Self { store };
        }
        let attempts = Outside {
            name,
            ledger: OnceLock::new(),
        };
        Self {
            store: store.with_attempts(Arc::new(attempts)),
        }
    }

    /// Be the only program on this computer that sends this delivery, until the file is
    /// dropped or the program ends. `None` while another one is.
    pub fn alone(&self, id: &str) -> io::Result<Option<File>> {
        let folder = self.store.folder().join("sending");
        let mut made = DirBuilder::new();
        made.recursive(true).mode(0o700).create(&folder)?;
        let mut options = File::options();
        options.create(true).truncate(false).write(true).mode(0o600);
        let file = options.open(folder.join(&hash(id)[..32]))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    /// The folder of a person's reports, and their name in the recovery ledger.
    fn name(owner: &Owner) -> String {
        let person = hash(&format!("{}\0{}", owner.product(), owner.person()));
        format!("reports-{}", &person[..16])
    }

    /// The name of a report in the clock and the ledger. It tells nothing.
    pub fn id(promise: &str) -> String {
        format!("{REPORT}{}", hash(promise))
    }

    /// The home chat gets a report under this name if it did not reach its first place.
    pub fn home_id(id: &str) -> String {
        format!("{id}/home")
    }

    /// Whether this report reached the home chat. After a restore only the ledger
    /// outside knows, and the report would start again at its first place.
    pub async fn reached_home(&self, id: &str) -> Result<bool, Error> {
        let ledger = Deliveries::new(&self.store);
        let receipt = ledger.arrived(&Self::home_id(id), Wall.now()).await?;
        Ok(receipt.is_some())
    }

    /// A conversation began to show this report and ended. Nobody may open
    /// another one, so the home chat gets it, unless the screen did show it. By the
    /// rule for a person's own screen, a line that comes twice costs less than one
    /// that never comes.
    pub async fn take_over(&self, delivery: &Delivery, now: At) -> Result<Taken, Error> {
        let (ledger, id) = (Deliveries::new(&self.store), &delivery.id);
        if delivery.state == State::Dispatching {
            let ends = delivery.changed_ms + SCREEN_MS;
            if ends > now.0 {
                return Ok(Taken::Later(ends));
            }
            let reason = "the conversation ended during the attempt".into();
            let lost = Sent::Unknown { reason };
            ledger.settle(id, delivery.attempts, lost, now).await?;
        }
        match ledger.caught_up(id, now).await?.state {
            State::Delivered(receipt) => return Ok(Taken::Shown(receipt.message)),
            State::Uncertain { .. } => {
                ledger.accept_duplicate(id, now).await?;
            }
            _ => {}
        }
        ledger.cancel(id, now).await?;
        Ok(Taken::Free)
    }

    /// The ledger never holds the words, so withdrawing them leaves no copy.
    pub fn letter(place: Place) -> Outbound {
        Outbound::text(place, "promised report")
    }

    /// Put every open promise on the clock, and drop what is over. Returns the
    /// promises that were not on it. Doing it again changes nothing.
    pub async fn plan<'a>(&self, open: &'a [Promised]) -> Result<Vec<&'a Promised>, Error> {
        let now = Wall.now();
        let clock = Clock::new(&self.store);
        let known: BTreeSet<_> = clock.schedules().await?.into_iter().map(|s| s.id).collect();
        let mut fresh = vec![];
        for promise in open {
            let id = Self::id(&promise.promise);
            if !known.contains(&id) {
                let at_ms = promise.due_ms;
                let once = Plan::new(When::Once { at_ms }, Misfire::CoalesceOne);
                clock.put(&id, once, now).await?;
                fresh.push(promise);
            }
        }
        let ledger = Deliveries::new(&self.store);
        let open: BTreeSet<_> = open.iter().map(|p| Self::id(&p.promise)).collect();
        for notice in ledger.notices().await? {
            let report = notice.delivery.split('/').next().unwrap_or_default();
            if !open.contains(report) {
                ledger.noted(&notice).await?;
            }
        }
        // A mail that went out under a name of the person's choice never goes again.
        let old = At(now.0.saturating_sub(KEPT_MS));
        ledger.forget(old, is_report).await?;
        Ok(fresh)
    }
}

/// What became of a report that a conversation was to show.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Taken {
    /// The conversation with this session showed it.
    Shown(String),
    /// Another place can have it.
    Free,
    /// It may still be on its way to the screen. Ask again then.
    Later(u64),
}

/// What one conversation does for the reports of its room.
pub(crate) struct Postman {
    pub mail: Mail,
    pub key: SessionKey,
    pub db: Sessions,
    /// The chat of a messenger that this conversation takes place in.
    pub origin: Option<String>,
    /// The state folder of the gateway that looks at the same sessions.
    pub gateway: Option<PathBuf>,
    pub events: SyncSender<Input>,
    /// The conversation stays open after a turn, so it can take others.
    pub stays: bool,
    pub(super) turns: super::turns::Turns,
}

impl Postman {
    pub fn new(sessions: &Path, key: &SessionKey, db: Sessions, events: SyncSender<Input>) -> Self {
        let home = crate::config::home().ok();
        // A gateway sees only the sessions of its own home.
        let same = |home: &PathBuf| {
            let theirs = home.join("sessions").canonicalize().ok();
            theirs.is_some() && theirs == sessions.canonicalize().ok()
        };
        Self {
            mail: Mail::at(sessions, &key.owner),
            key: key.clone(),
            db,
            origin: std::env::var(ORIGIN).ok().filter(|name| !name.is_empty()),
            gateway: home.filter(same).map(|home| home.join("telegram")),
            events,
            stays: true,
            turns: Default::default(),
        }
    }

    /// The turn that keeps a promise here, for whoever sees runs end.
    pub fn turn(&self) -> &super::turns::Turn {
        &self.turns.turn
    }

    pub(super) fn standing(&self) -> crate::telegram::Standing {
        self.gateway
            .as_deref()
            .map(crate::telegram::standing)
            .unwrap_or_default()
    }

    /// Put the promises of the room on the clock.
    pub async fn plan(&self, room: &Room) {
        self.put(room, false).await;
    }

    /// The last answer promised something. Say that it is booked and where the
    /// report will arrive, while the person can still choose another place.
    pub async fn booked(&self, room: &Room) {
        self.put(room, true).await;
    }

    async fn put(&self, room: &Room, announce: bool) {
        let result = async {
            let open = room.promised().await.map_err(String::from)?;
            let fresh = self.mail.plan(&open).await.map_err(|e| e.to_string())?;
            let here = |p: &&&Promised| p.spoken && p.session.as_ref() == Some(&self.key.name);
            for promise in fresh.iter().filter(|_| announce).filter(here) {
                let arrives = if self.origin.is_some() {
                    Arrives::Origin
                } else if self.standing().home.is_some() {
                    match promise.kind {
                        Kind::Reminder => Arrives::Home,
                        Kind::Action => Arrives::HereOrHome,
                    }
                } else {
                    Arrives::Conversation
                };
                let event = Event::PromiseBooked {
                    promise: promise.promise.clone(),
                    agent: promise.agent.clone(),
                    due_ms: promise.due_ms,
                    text: promise.text.clone(),
                    arrives,
                };
                hand(&self.events, Input::live(event)).await;
            }
            Ok::<_, String>(())
        };
        if let Err(cause) = result.await {
            // The room keeps it. An open conversation still shows it when due.
            eprintln!("psyche: a promised report is not on the shared clock yet ({cause})");
        }
    }

    /// Show a report on this screen if it belongs here. `origin` is where it was
    /// promised.
    pub async fn show(&self, promise: &str, origin: Option<&str>, event: Event) -> Shown {
        let standing = self.standing();
        if origin.is_some() || (standing.home.is_some() && standing.running) {
            return Shown::Later(ELSEWHERE_MS);
        }
        match self.deliver(&Mail::id(promise), event).await {
            Ok(shown) => shown,
            Err(cause) => {
                eprintln!("psyche: cannot deliver a promised report now ({cause})");
                Shown::Later(ELSEWHERE_MS)
            }
        }
    }

    async fn deliver(&self, id: &str, event: Event) -> Result<Shown, Error> {
        if self.mail.reached_home(id).await? {
            return Ok(Shown::Yes);
        }
        let ledger = Deliveries::new(&self.mail.store);
        let now = Wall.now();
        let place = Place {
            channel: SCREEN.into(),
            room: self.key.name.clone(),
            topic: None,
        };
        let delivery = match ledger.get(id).await? {
            Some(delivery) => delivery,
            None => ledger.enqueue(id, &Mail::letter(place), now).await?,
        };
        let another = |message: &Outbound| message.place.channel != SCREEN;
        if delivery.message.as_ref().is_some_and(another) {
            return Ok(Shown::Later(ELSEWHERE_MS));
        }
        if delivery.state == State::Dispatching {
            let left = (delivery.changed_ms + SCREEN_MS).saturating_sub(now.0);
            if left > 0 {
                return Ok(Shown::Later(left.min(ELSEWHERE_MS)));
            }
            let reason = "the conversation ended during the attempt".into();
            let lost = Sent::Unknown { reason };
            ledger.settle(id, delivery.attempts, lost, now).await?;
        }
        let delivery = ledger.caught_up(id, now).await?;
        if matches!(delivery.state, State::Uncertain { .. }) {
            // A rule of this product: a line that comes twice on the person's
            // own screen costs less than a reminder that never comes.
            ledger.accept_duplicate(id, now).await?;
        }
        let mut channels = Channels::default();
        let (event, gone) = (Mutex::new(Some(event)), Arc::new(Mutex::new(false)));
        channels.add_sender(Arc::new(Screen {
            events: self.events.clone(),
            event,
            gone: gone.clone(),
        }))?;
        let sent = channels.deliver(&self.mail.store, id, &|| Wall.now()).await;
        if *gone.lock().unwrap_or_else(PoisonError::into_inner) {
            return Ok(Shown::Gone);
        }
        Ok(match sent {
            Ok(delivery) if matches!(delivery.state, State::Delivered(_)) => Shown::Yes,
            Ok(delivery) if delivery.message.is_none() => Shown::Later(ELSEWHERE_MS),
            // Another conversation was faster, or its result is not in yet.
            Ok(_) | Err(Error::InFlight | Error::NotYet(_)) => Shown::Later(1_000),
            Err(Error::Finished) => Shown::Later(ELSEWHERE_MS),
            Err(error) => return Err(error),
        })
    }
}

struct Screen {
    events: SyncSender<Input>,
    event: Mutex<Option<Event>>,
    /// Nobody reads the events of this conversation any more.
    gone: Arc<Mutex<bool>>,
}

impl Sends for Screen {
    fn name(&self) -> &str {
        SCREEN
    }

    fn send<'a>(&'a self, _: &'a str, message: &'a Outbound) -> BoxFuture<'a, Sent> {
        Box::pin(async move {
            let event = self
                .event
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            let (done, shown) = tokio::sync::oneshot::channel();
            let read = match event {
                Some(event) => hand(&self.events, Input::Shown(Box::new(event), done)).await,
                None => false,
            };
            if !read {
                *self.gone.lock().unwrap_or_else(PoisonError::into_inner) = true;
                return Sent::Refused {
                    reason: "nobody reads this conversation".into(),
                    retry_after_ms: Some(0),
                };
            }
            // Waiting in the queue is no delivery. The session can end first.
            match shown.await {
                Ok(()) => Sent::Delivered(Receipt {
                    message: message.place.room.clone(),
                    at_ms: Wall.now().0,
                }),
                Err(_) => {
                    *self.gone.lock().unwrap_or_else(PoisonError::into_inner) = true;
                    Sent::Unknown {
                        reason: "the conversation ended before it showed this".into(),
                    }
                }
            }
        })
    }

    /// A screen keeps no list of what it has shown.
    fn look_up<'a>(&'a self, _: &'a str, _: &'a Outbound) -> BoxFuture<'a, Found> {
        Box::pin(async { Found::Unknown })
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use psys_backend::store::Store;
    use std::sync::mpsc::{Receiver, sync_channel};

    pub fn postman(dir: &Path, session: &str) -> (Arc<Postman>, Receiver<Input>) {
        let (events, seen) = sync_channel(4);
        let owner = Owner::new("desk", "local", "core").unwrap();
        let postman = Postman {
            mail: Mail::at(dir, &owner),
            key: SessionKey {
                owner,
                name: session.into(),
            },
            db: Sessions::at(dir),
            origin: None,
            gateway: None,
            events,
            stays: true,
            turns: Default::default(),
        };
        (Arc::new(postman), seen)
    }

    fn event() -> Event {
        Event::CheckIn {
            agent: "core".into(),
            text: "Tea".into(),
        }
    }

    async fn state(postman: &Postman) -> State {
        let ledger = Deliveries::new(&postman.mail.store);
        ledger.get(&Mail::id("p")).await.unwrap().unwrap().state
    }

    /// Take the next event and say whether it was shown.
    async fn next(seen: &Receiver<Input>) -> tokio::sync::oneshot::Sender<()> {
        loop {
            match seen.try_recv() {
                Ok(Input::Shown(_, done)) => return done,
                Ok(_) => panic!("another input"),
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(2)).await,
            }
        }
    }

    #[tokio::test]
    async fn two_conversations_show_a_report_once_and_only_a_shown_one_counts() {
        let dir = tempfile::tempdir().unwrap();
        let (one, seen) = postman(dir.path(), "one");
        let (two, _other) = postman(dir.path(), "two");
        let showing = tokio::spawn({
            let one = one.clone();
            async move { one.show("p", None, event()).await }
        });
        let done = next(&seen).await;
        assert_eq!(state(&one).await, State::Dispatching);
        assert!(matches!(
            two.show("p", None, event()).await,
            Shown::Later(_)
        ));
        done.send(()).unwrap();
        assert_eq!(showing.await.unwrap(), Shown::Yes);
        // A crash before the room knew it asks the ledger again, not the person.
        assert_eq!(two.show("p", None, event()).await, Shown::Yes);
        assert!(seen.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_report_lost_with_its_conversation_comes_in_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let (one, seen) = postman(dir.path(), "one");
        let showing = tokio::spawn({
            let one = one.clone();
            async move { one.show("p", None, event()).await }
        });
        // It was taken from the queue, and the program ended.
        drop(next(&seen).await);
        assert_eq!(showing.await.unwrap(), Shown::Gone);
        assert!(matches!(state(&one).await, State::Uncertain { .. }));

        // Nobody reads this one at all, so it certainly did not arrive.
        let (gone, closed) = postman(dir.path(), "two");
        drop(closed);
        assert_eq!(gone.show("p", None, event()).await, Shown::Gone);
        assert!(matches!(
            state(&one).await,
            State::Failed {
                retry_ms: Some(_),
                ..
            }
        ));

        let (next_one, seen) = postman(dir.path(), "three");
        let showing = tokio::spawn(async move { next_one.show("p", None, event()).await });
        next(&seen).await.send(()).unwrap();
        assert_eq!(showing.await.unwrap(), Shown::Yes);
    }

    #[tokio::test]
    async fn a_report_shown_after_the_backup_does_not_come_again_after_a_restore() {
        let (dir, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let owner = Owner::new("desk", "local", "core").unwrap();
        let ledger = psys_storage::recovery::Ledger::create(state.path()).unwrap();
        let open = |session: &str| {
            let (postman, seen) = postman(dir.path(), session);
            let mut postman = Arc::into_inner(postman).unwrap();
            let name = Mail::name(&owner);
            let attempts = Outside {
                ledger: LedgerAttempts::new(ledger.clone(), &*name).into(),
                name,
            };
            postman.mail.store = postman.mail.store.with_attempts(Arc::new(attempts));
            (postman, seen)
        };
        let (one, seen) = open("one");
        let showing = tokio::spawn(async move { one.show("p", None, event()).await });
        next(&seen).await.send(()).unwrap();
        assert_eq!(showing.await.unwrap(), Shown::Yes);

        // The restored folder holds no reports, and its room asks for this one.
        let forget = || {
            for entry in std::fs::read_dir(dir.path()).unwrap() {
                std::fs::remove_dir_all(entry.unwrap().path()).unwrap();
            }
        };
        forget();
        let (two, seen) = open("two");
        assert_eq!(two.show("p", None, event()).await, Shown::Yes);
        assert!(seen.try_recv().is_err());

        // A conversation only recorded this one again before it ended. The gateway
        // must not hand it on, and learns which conversation showed it.
        let (id, now) = (Mail::id("p"), Wall.now());
        let attempts = two.mail.store.attempts().unwrap();
        let receipt = r#"{"message":"three","at_ms":1}"#;
        let shown = Stage::Delivered(receipt.into());
        forget();
        let ledger = Deliveries::new(&two.mail.store);
        let letter = Mail::letter(Place {
            channel: SCREEN.into(),
            room: "two".into(),
            topic: None,
        });
        let again = ledger.enqueue(&id, &letter, now).await.unwrap();
        assert_eq!(again.state, State::Planned);
        let taken = two.mail.take_over(&again, now).await.unwrap();
        assert_eq!(taken, Taken::Shown("one".into()));

        // The program ended after the receipt reached the ledger and before the row.
        ledger.enqueue("late", &letter, now).await.unwrap();
        ledger.claim("late", now).await.unwrap();
        attempts.record("late", 1, shown).await.unwrap();
        let row = ledger.get("late").await.unwrap().unwrap();
        let soon = two.mail.take_over(&row, now).await.unwrap();
        assert!(matches!(soon, Taken::Later(_)));
        let later = At(now.0 + SCREEN_MS);
        let taken = two.mail.take_over(&row, later).await.unwrap();
        assert_eq!(taken, Taken::Shown("three".into()));

        // This one went to the home chat, which the restored store does not know.
        let home = Mail::home_id(&Mail::id("q"));
        attempts.begin(&home, 1).await.unwrap();
        let proof = Stage::Delivered(r#"{"message":"77","at_ms":1}"#.into());
        attempts.record(&home, 1, proof).await.unwrap();
        assert_eq!(two.show("q", None, event()).await, Shown::Yes);
        assert!(seen.try_recv().is_err());
    }

    /// `psyche mail` keeps its deliveries in the same store.
    #[tokio::test]
    async fn planning_reports_frees_no_id_of_a_mail() {
        let dir = tempfile::tempdir().unwrap();
        let (one, _seen) = postman(dir.path(), "one");
        let ledger = Deliveries::new(&one.mail.store);
        let place = Place {
            channel: "mail".into(),
            room: "bo@x.example".into(),
            topic: None,
        };
        let letter = Outbound::text(place, "See you.");
        let long_ago = At(Wall.now().0 - KEPT_MS - 1_000);
        let sent = Sent::Delivered(Receipt {
            message: "1".into(),
            at_ms: 1,
        });
        for id in ["mail-trip", &Mail::id("p"), &Mail::home_id(&Mail::id("p"))] {
            ledger.enqueue(id, &letter, long_ago).await.unwrap();
            ledger.claim(id, long_ago).await.unwrap();
            let sent = ledger.settle(id, 1, sent.clone(), long_ago).await;
            sent.unwrap();
        }
        for _ in 0..2 {
            one.mail.plan(&[]).await.unwrap();
        }
        let left = async |id: &str| ledger.get(id).await.unwrap().map(|own| own.state);
        assert!(matches!(left("mail-trip").await, Some(State::Delivered(_))));
        assert_eq!(left(&Mail::id("p")).await, None);
        assert_eq!(left(&Mail::home_id(&Mail::id("p"))).await, None);
        // The same mail again is the one that went out, and it ends there.
        let again = ledger.enqueue("mail-trip", &letter, Wall.now()).await;
        assert!(matches!(again.unwrap().state, State::Delivered(_)));
    }

    /// The ledger outside tells a mail from another one under its name. A report is
    /// the same one wherever it goes.
    #[tokio::test]
    async fn the_outside_ledger_keeps_what_a_mail_was_and_not_a_report() {
        let state = tempfile::tempdir().unwrap();
        let ledger = psys_storage::recovery::Ledger::create(state.path()).unwrap();
        let outside = Outside {
            name: "one".into(),
            ledger: LedgerAttempts::new(ledger, "one").into(),
        };
        let (content, report) = (hash("See you."), Mail::id("p"));
        for id in ["mail-trip", &report, &Mail::home_id(&report)] {
            outside.name(id, &content).await.unwrap();
            let kept = outside.content(id).await.unwrap();
            assert_eq!(kept.is_some(), id == "mail-trip", "{id}");
        }
    }

    #[tokio::test]
    async fn a_report_from_a_chat_waits_for_its_gateway() {
        let dir = tempfile::tempdir().unwrap();
        let (one, seen) = postman(dir.path(), "one");
        let shown = one.show("p", Some("dm:5"), event()).await;
        assert_eq!(shown, Shown::Later(ELSEWHERE_MS));
        assert!(seen.try_recv().is_err());
    }
}
