// SPDX-License-Identifier: AGPL-3.0-only
//! Collects what happened in this folder to teach models later, and takes the
//! ratings of a person. It follows the journals, the ledger and the receipts,
//! so it asks no model anything and a conversation never waits for it.
use crate::{
    cli::Exit,
    config,
    live::Wall,
    pieria::Product,
    program::{Backend as _, Failure},
    seat,
};
pub mod command;
mod originals;
pub(crate) mod recall;

use psys_corpus::{
    Batch, Collector, Fault, Reached, Store, Worker,
    journal::{Session, episode_id, original},
    seat as ledger,
};
use psys_corpus_pg::PgCorpus;
use psys_model::Clock as _;
use psys_outlets::{
    Cancel, Owner,
    commit::RecordReader,
    corpus::{Address, Episode, EpisodeKind, Lineage, Module, Origin, Signal},
    store::StoreError,
};
use psys_runtime::drive::receipts::{FileReceipts, Mark};
use psys_session_journal::{Sessions, Trace, journals::Edition};
use psys_types::{Entry, Item, SessionKey};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::watch, time};
use tokio_postgres::Config;

pub(crate) const SETTING: &str = "PSYCHE_CORPUS";
const EVERY: Duration = Duration::from_secs(60);
const LAST: Duration = Duration::from_secs(2);
/// Steps in one transaction, so that a long history never holds one for long.
const PAGE: usize = 128;
/// How deep a task can stand below its conversation before its root is its own.
const DEPTH: usize = 16;

/// Where a folder that is bound to PostgreSQL collects.
#[derive(Clone)]
pub(crate) struct Place {
    pub config: Config,
    /// The ledger of the folder.
    pub seat: String,
}

/// The engines that write to the ledger here, each with the owner it writes for.
pub(crate) type Streams = BTreeSet<(String, [String; 3])>;

pub(crate) fn stream(engine: &str, owner: &Owner) -> (String, [String; 3]) {
    let parts = [owner.product(), owner.person(), owner.agent()];
    (engine.into(), parts.map(str::to_owned))
}

/// Everything that one session needs to collect.
pub(crate) struct Collection {
    pub collector: Collector,
    worker: Worker,
    store: Arc<PgCorpus>,
    place: Place,
}

impl Collection {
    pub fn new(place: Place) -> Self {
        let (collector, worker) = Collector::new();
        Self {
            collector,
            worker,
            store: Arc::new(PgCorpus::new(place.config.clone())),
            place,
        }
    }

    /// For the judgments of this conversation, which no record has. `items` are
    /// the lines of its journal so far.
    pub fn witness(
        &self,
        key: &SessionKey,
        items: &[Item],
        sessions: &Sessions,
    ) -> Arc<psys_kit::judgments::Witness> {
        let id = episode_id(&self.place.seat, key);
        let told = episode_of(sessions, &self.place.seat, key, items);
        let (seat, key, sessions) = (self.place.seat.clone(), key.clone(), sessions.clone());
        // The first episode that arrives stays, so it has to be that of the
        // journal. The one of a new conversation has only a few lines by then.
        let find = move || {
            let read = || {
                let trace = sessions.trace(&key).ok()?;
                episode_of(&sessions, &seat, &key, &trace.items)
            };
            told.clone().or_else(read).unwrap_or_else(|| {
                let id = episode_id(&seat, &key);
                Episode {
                    lineage: Lineage::top(&id, Origin::Person),
                    owner: key.owner.clone(),
                    module: Module::Icarus,
                    kind: EpisodeKind::Conversation,
                    at: Wall.now(),
                    id,
                }
            })
        };
        let process = format!("{}-{}", Wall.now().0, std::process::id());
        let corpus = Arc::new(self.collector.clone());
        let seat = self.place.seat.clone();
        let witness = psys_kit::judgments::Witness::new(corpus, &id, find, &process);
        Arc::new(witness.placing(move |source| original(source, &seat)))
    }

    /// Follow this folder until `cancel`: at the start, after every turn and now
    /// and then. A failure is said once and never holds up a conversation.
    pub async fn keep(self, source: Source, mut wakes: watch::Receiver<()>, cancel: Cancel) {
        let Self {
            collector,
            worker,
            store,
            place,
        } = self;
        let ended = Cancel::default();
        let asked = worker.run(store.as_ref(), &ended);
        let finished = Finished::at(&source.dir);
        let mut tail = Tail {
            collector,
            store: store.clone(),
            seat: place.seat,
            source,
            read: HashMap::new(),
            editions: HashMap::new(),
            lineages: HashMap::new(),
            receipts: HashMap::new(),
            finished,
        };
        // A conversation that waits for its engines at the end never cancels. It
        // lets go of the wakes, and a round that hangs gets a short time then.
        let mut open = wakes.clone();
        let over = async {
            while open.changed().await.is_ok() {}
            time::sleep(LAST).await;
        };
        let follow = async {
            let mut over = std::pin::pin!(over);
            let mut said = false;
            loop {
                let done = tokio::select! {
                    () = cancel.cancelled() => break,
                    () = &mut over => break,
                    done = tail.follow(None) => done,
                };
                if let Err(cause) = &done
                    && !said
                {
                    let (Fault::Unavailable(why) | Fault::Refused(why)) = cause;
                    crate::report()(&format!("the collection for training is behind ({why})"));
                }
                said = done.is_err();
                tail.finished.save();
                tokio::select! {
                    () = cancel.cancelled() => break,
                    woken = wakes.changed() => if woken.is_err() { break },
                    () = time::sleep(EVERY) => {}
                }
            }
            // The last turn of this conversation belongs in it too. Older ones
            // that are still open come the next time.
            let current = tail.source.current.clone();
            let _ = time::timeout(LAST, tail.follow(Some(&current))).await;
            tail.finished.save();
            ended.cancel();
        };
        // Once `follow` is over, what waits gets the same short time.
        let finish = async {
            follow.await;
            time::sleep(LAST).await;
        };
        tokio::select! {
            () = asked => {}
            () = finish => {}
        }
    }
}

/// The records of one folder.
pub(crate) struct Source {
    pub dir: PathBuf,
    pub sessions: Sessions,
    pub current: SessionKey,
    pub ledger: Arc<dyn RecordReader>,
    pub receipts: Arc<FileReceipts>,
    pub streams: Streams,
    /// Whether the product wants to learn how people take its work.
    pub signals: bool,
}

struct Tail {
    collector: Collector,
    store: Arc<PgCorpus>,
    seat: String,
    source: Source,
    /// The state that each journal was read in.
    read: HashMap<SessionKey, Edition>,
    /// The state of each journal as this round began, for every owner it met.
    editions: HashMap<Owner, HashMap<String, Option<Edition>>>,
    lineages: HashMap<SessionKey, Lineage>,
    receipts: HashMap<Owner, Mark>,
    finished: Finished,
}

type Done = Result<(), Fault>;

/// Why one session was not recorded.
enum Stopped {
    /// Its journal did not answer. The others can go on.
    Unread(String),
    Store(Fault),
}

impl From<Fault> for Stopped {
    fn from(fault: Fault) -> Self {
        Self::Store(fault)
    }
}

fn unread(cause: &StoreError) -> String {
    match cause {
        StoreError::Unsure(why) => format!("a conversation cannot be read: {why}"),
        other => format!("a conversation cannot be read: {other:?}"),
    }
}

impl Tail {
    /// Bring everything up to date, or only this session and what the engines
    /// did. One journal that cannot be read holds up no other.
    async fn follow(&mut self, only: Option<&SessionKey>) -> Done {
        let mut owners = HashSet::from([self.source.current.owner.clone()]);
        self.editions.clear();
        let mut keys = match only {
            Some(key) => vec![key.clone()],
            None => self.keys().await?,
        };
        let mut seen: HashSet<_> = keys.iter().cloned().collect();
        let mut unread = None;
        while let Some(key) = keys.pop() {
            let children = match self.session(&key).await {
                Ok(children) => children,
                Err(Stopped::Unread(why)) => {
                    unread.get_or_insert(why);
                    continue;
                }
                Err(Stopped::Store(fault)) => return Err(fault),
            };
            for child in children {
                if seen.insert(child.clone()) {
                    keys.push(child);
                }
            }
        }
        for (engine, [product, person, agent]) in self.source.streams.clone() {
            if let Some(owner) = Owner::new(&product, &person, &agent) {
                self.decisions(&engine, &owner).await?;
                owners.insert(owner);
            }
        }
        for owner in &owners {
            self.calls(owner).await?;
        }
        unread.map_or(Ok(()), |why| Err(Fault::Unavailable(why)))
    }

    /// The conversations of this owner. This one is taken from the end first.
    async fn keys(&mut self) -> Result<Vec<SessionKey>, Fault> {
        let current = self.source.current.clone();
        let names = self.editions(&current.owner).await?.keys().cloned();
        let mut keys: Vec<_> = names
            .map(|name| SessionKey {
                name,
                owner: current.owner.clone(),
            })
            .collect();
        keys.sort_by(|a, b| (*a == current, &a.name).cmp(&(*b == current, &b.name)));
        Ok(keys)
    }

    async fn editions(
        &mut self,
        owner: &Owner,
    ) -> Result<&HashMap<String, Option<Edition>>, Fault> {
        if !self.editions.contains_key(owner) {
            let (sessions, of) = (self.source.sessions.clone(), owner.clone());
            let listed = tokio::task::spawn_blocking(move || sessions.editions(&of)).await;
            let listed = listed.map_err(|cause| Fault::Unavailable(cause.to_string()))?;
            let listed = listed.map_err(|cause| Fault::Unavailable(unread(&cause)))?;
            self.editions
                .insert(owner.clone(), listed.into_iter().collect());
        }
        Ok(&self.editions[owner])
    }

    /// Record the new lines of one session. Returns the tasks it gave away.
    async fn session(&mut self, key: &SessionKey) -> Result<Vec<SessionKey>, Stopped> {
        // Asked before the lines are read. A write in between shows as a change
        // next time.
        let editions = self.editions(&key.owner).await?;
        let edition = editions.get(&key.name).cloned().flatten();
        if edition.is_some() && self.read.get(key) == edition.as_ref() {
            return Ok(Vec::new());
        }
        let stream = episode_id(&self.seat, key);
        let reached = self.store.reached(&stream).await?;
        if *key != self.source.current
            && let Some(edition) = &edition
            && self.finished.has(&stream, edition, reached)
        {
            self.read.insert(key.clone(), edition.clone());
            return Ok(Vec::new());
        }
        let trace = match self.trace(key).await {
            Ok(trace) => trace,
            Err(StoreError::Damaged { .. } | StoreError::Newer { .. }) => {
                // Another turn can repair it, and its edition changes then.
                self.read
                    .extend(edition.map(|edition| (key.clone(), edition)));
                return Ok(Vec::new());
            }
            Err(cause) => return Err(Stopped::Unread(unread(&cause))),
        };
        let parent = self.parent(&trace).await;
        let source = |item: &psys_types::Item, part| trace.source(item, part);
        let session = Session {
            seat: &self.seat,
            key,
            items: &trace.items,
            inherited: trace.inherited,
            parent: parent.as_ref(),
            source: &source,
        };
        let mut after = reached.map(|last| last.position);
        for mut batch in session.pages(after, PAGE) {
            let steps = batch.observations.iter().flat_map(|seen| &seen.steps);
            let last = steps.map(|step| step.address.position).max();
            if !self.source.signals {
                batch.signals.clear();
            }
            self.collector.keep(self.store.as_ref(), batch).await?;
            after = last.or(after);
        }
        if let Some(edition) = edition {
            self.finished.note(stream, edition.clone(), after);
            self.read.insert(key.clone(), edition);
        }
        let children = trace.items.iter().filter_map(|item| match &item.event {
            Entry::ChildStarted(child) => Some(child.child.clone()),
            _ => None,
        });
        Ok(children.collect())
    }

    // Reading and checking a long journal takes a while, and the conversation
    // runs on the same threads.
    async fn trace(&self, key: &SessionKey) -> Result<Trace, StoreError> {
        let (sessions, key) = (self.source.sessions.clone(), key.clone());
        let read = tokio::task::spawn_blocking(move || sessions.trace(&key));
        let read = read.await;
        read.unwrap_or_else(|cause| Err(StoreError::Unsure(cause.to_string())))
    }

    /// The lineage of the conversation above this task.
    async fn parent(&mut self, trace: &Trace) -> Option<Lineage> {
        let first = above(&trace.items)?;
        if let Some(known) = self.lineages.get(&first) {
            return Some(known.clone());
        }
        let (sessions, seat) = (self.source.sessions.clone(), self.seat.clone());
        let key = first.clone();
        let read = tokio::task::spawn_blocking(move || lineage(&sessions, &seat, key));
        let lineage = read.await.ok()?;
        self.lineages.insert(first, lineage.clone());
        Some(lineage)
    }

    async fn decisions(&self, engine: &str, owner: &Owner) -> Done {
        let stream = ledger::Stream {
            seat: &self.seat,
            engine,
            owner,
        };
        let name = stream.decisions();
        let away = |cause: psys_outlets::commit::Unsure| Fault::Unavailable(cause.0);
        let reached = self.store.reached(&name).await?;
        let mut after = reached.map_or(0, |last| last.position);
        loop {
            let reader = &self.source.ledger;
            let done = reader.done(engine, owner, after, PAGE).await;
            let done = done.map_err(away)?;
            let Some((last, _)) = done.last() else {
                return Ok(());
            };
            let mut records = Vec::new();
            let mut from = after;
            loop {
                let page = reader.read(engine, owner, from, PAGE).await.map_err(away)?;
                let Some(end) = page.last().map(|record| record.seq) else {
                    break;
                };
                records.extend(page.into_iter().filter(|record| record.seq <= *last));
                if end >= *last {
                    break;
                }
                from = end;
            }
            let mut batch = stream.finished(&done, &records, Wall.now());
            if !self.source.signals {
                batch.signals.clear();
            }
            self.collector.keep(self.store.as_ref(), batch).await?;
            after = *last;
        }
    }

    async fn calls(&mut self, owner: &Owner) -> Done {
        let name = ledger::receipts(&self.seat, owner);
        let mut mark = match self.receipts.get(owner) {
            Some(mark) => *mark,
            None => {
                let reached = self.store.reached(&name).await?;
                Mark::behind(reached.map_or(0, |last| last.position))
            }
        };
        loop {
            let (receipts, of) = (self.source.receipts.clone(), owner.clone());
            let read = tokio::task::spawn_blocking(move || {
                let attempts = receipts.after(&of, &mut mark, PAGE);
                attempts.map(|attempts| (attempts, mark))
            });
            let Ok(Ok((attempts, next))) = read.await else {
                return Ok(());
            };
            let observations = attempts.iter().map(|(line, attempt)| {
                let stream = ledger::Stream {
                    seat: &self.seat,
                    engine: &attempt.engine,
                    owner,
                };
                stream.asked(&attempt.step, *line, &attempt.receipt)
            });
            let batch = Batch {
                observations: observations.collect(),
                signals: Vec::new(),
            };
            let more = !attempts.is_empty();
            if more {
                self.collector.keep(self.store.as_ref(), batch).await?;
            }
            mark = next;
            self.receipts.insert(owner.clone(), mark);
            if !more {
                return Ok(());
            }
        }
    }
}

/// The session that gave this one its task, if it is one.
fn above(items: &[Item]) -> Option<SessionKey> {
    match items.first().map(|item| &item.event) {
        Some(Entry::Opened(opening)) => opening.parent.as_ref().map(|link| link.parent.clone()),
        _ => None,
    }
}

/// The lineage of the conversation at the top of `key`.
fn lineage(sessions: &Sessions, seat: &str, key: SessionKey) -> Lineage {
    let mut root = key;
    for _ in 0..DEPTH {
        let trace = sessions.trace(&root).ok();
        match trace.and_then(|trace| above(&trace.items)) {
            Some(next) => root = next,
            None => break,
        }
    }
    Lineage::top(&episode_id(seat, &root), Origin::Person)
}

fn episode_of(
    sessions: &Sessions,
    seat: &str,
    key: &SessionKey,
    items: &[Item],
) -> Option<Episode> {
    let parent = above(items).map(|above| lineage(sessions, seat, above));
    psys_corpus::journal::episode(seat, key, items, parent.as_ref())
}

/// Which journals are in the collection to their last line, so that the next
/// start reads only what changed. Losing it costs time and nothing else.
#[derive(Default)]
struct Finished {
    path: PathBuf,
    /// The edition of each, and the last of its lines that is a step.
    all: BTreeMap<String, (Edition, Option<u64>)>,
    changed: bool,
}

impl Finished {
    fn at(dir: &Path) -> Self {
        let path = dir.join("corpus.finished");
        let all = std::fs::read(&path).ok();
        let all = all.and_then(|text| serde_json::from_slice(&text).ok());
        Self {
            all: all.unwrap_or_default(),
            path,
            changed: false,
        }
    }

    /// The store is asked too, because it can come from an older backup.
    fn has(&self, stream: &str, edition: &str, reached: Option<Reached>) -> bool {
        let position = reached.map(|last| last.position);
        self.all
            .get(stream)
            .is_some_and(|(read, last)| read == edition && *last == position)
    }

    fn note(&mut self, stream: String, edition: Edition, position: Option<u64>) {
        let now = (edition, position);
        if self.all.get(&stream) != Some(&now) {
            self.all.insert(stream, now);
            self.changed = true;
        }
    }

    fn save(&mut self) {
        if !std::mem::take(&mut self.changed) {
            return;
        }
        let part = self.path.with_extension(format!("{}", std::process::id()));
        let text = serde_json::to_vec(&self.all).unwrap_or_default();
        let done = std::fs::write(&part, text).and_then(|()| std::fs::rename(&part, &self.path));
        if done.is_err() {
            let _ = std::fs::remove_file(&part);
        }
    }
}

const USAGE: &str =
    "expected psyche feedback good or bad, then a few words, with --session ID and --sessions DIR";

#[derive(Debug, PartialEq, Eq)]
struct Rating {
    good: bool,
    reason: Option<String>,
    session: Option<String>,
    sessions: Option<PathBuf>,
}

fn parse(args: &[String]) -> Result<Rating, &'static str> {
    let mut args = args.iter().skip(1);
    let good = match args.next().map(String::as_str) {
        Some("good") => true,
        Some("bad") => false,
        _ => return Err(USAGE),
    };
    let (mut words, mut session, mut sessions) = (Vec::new(), None, None);
    while let Some(arg) = args.next() {
        let mut value = || {
            let value = args.next().filter(|value| !value.trim().is_empty());
            value.cloned().ok_or(USAGE)
        };
        match arg.as_str() {
            "--session" => session = Some(value()?),
            "--sessions" => sessions = Some(PathBuf::from(value()?)),
            flag if flag.starts_with("--") => return Err(USAGE),
            word => words.push(word),
        }
    }
    let reason = words.join(" ");
    Ok(Rating {
        good,
        reason: (!reason.trim().is_empty()).then_some(reason),
        session,
        sessions,
    })
}

fn folder(given: Option<PathBuf>) -> Result<PathBuf, Failure> {
    match given {
        Some(dir) => Ok(dir),
        None => Ok(config::home()
            .map_err(|e| Failure::new(Exit::Config, e))?
            .join("sessions")),
    }
}

/// `psyche feedback`: rates the last answer of a conversation.
///
/// # Errors
/// Returns the reason the rating was not stored.
pub fn execute(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let rating = parse(args).map_err(|e| Failure::new(Exit::Usage, e))?;
    let product = Product::load()?;
    if !product.feedback().explicit {
        let why = "this product does not ask for ratings (feedback in product.yaml)";
        return Err(Failure::new(Exit::Config, why));
    }
    let dir = folder(rating.sessions)?;
    let sessions = crate::journals::of(&dir)?;
    let app = crate::live::App::command();
    let rows = app.list(&dir)?;
    let id = crate::listing::resolve(&rows, rating.session.as_deref())
        .map_err(|e| Failure::new(Exit::Session, e))?;
    let key = crate::index::session(&product.owner, id);
    let unread = |_| Failure::new(Exit::Session, "cannot read this conversation");
    let trace = sessions.trace(&key).map_err(unread)?;
    let answers = trace.items.iter().rev();
    let answer = answers
        .filter(|item| item.seq > trace.inherited)
        .find(|item| matches!(item.event, Entry::Answer { .. }));
    let Some(answer) = answer else {
        return Err(Failure::new(
            Exit::Session,
            "there is no answer to rate yet",
        ));
    };
    let rt = runtime()?;
    let stored = rt.block_on(async {
        let Some(place) = place(&dir).await? else {
            let why = format!(
                "ratings are collected in PostgreSQL. Set {}=managed and {SETTING}=on",
                crate::database::SETTING
            );
            return Err(Failure::new(Exit::Config, why));
        };
        let episode = episode_id(&place.1.seat, &key);
        let about = Address {
            stream: episode.clone(),
            position: answer.seq,
            revision: answer.revision,
        };
        let now = Wall.now();
        let reason = rating.reason.as_deref();
        let signal = Signal::feedback(&episode, Some(about), rating.good, reason, now);
        let batch = Batch {
            signals: vec![signal],
            ..Batch::default()
        };
        let store = PgCorpus::new(place.1.config.clone());
        let failed = |fault| match fault {
            Fault::Unavailable(why) | Fault::Refused(why) => Failure::new(Exit::Session, why),
        };
        store.keep(&batch).await.map_err(failed)
    });
    stored?;
    writeln!(out, "Thank you. The last answer of {id} is rated {}.", {
        if rating.good { "good" } else { "bad" }
    })?;
    Ok(Exit::Success)
}

fn runtime() -> Result<tokio::runtime::Runtime, Failure> {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    Ok(builder.worker_threads(2).enable_all().build()?)
}

/// The place of a folder, with the seat that keeps its database running.
async fn place(dir: &Path) -> Result<Option<(Arc<dyn psys_kit::seat::CoreSeat>, Place)>, Failure> {
    let setting = std::env::var_os(crate::database::SETTING);
    let selected = seat::select_for_chat(dir, setting.as_deref(), &mut Vec::new()).await?;
    Ok(selected.corpus.map(|place| (selected.seat, place)))
}

/// What `psyche doctor` says about the collection, if there is anything to say.
/// `sessions` are the conversations where this folder keeps them.
pub(crate) async fn overdue(
    place: &Place,
    sessions: &Sessions,
    dir: &Path,
    owner: &Owner,
) -> Option<String> {
    let nothing = |why| Some(format!("the collection for training takes nothing ({why})"));
    let editions = match sessions.editions(owner) {
        Ok(editions) => editions,
        Err(cause) => return nothing(unread(&cause)),
    };
    let store = PgCorpus::new(place.config.clone());
    let finished = Finished::at(dir);
    for (name, edition) in editions {
        let key = SessionKey {
            name,
            owner: owner.clone(),
        };
        let stream = episode_id(&place.seat, &key);
        let reached = match store.reached(&stream).await {
            Ok(reached) => reached,
            Err(Fault::Unavailable(why) | Fault::Refused(why)) => return nothing(why),
        };
        if edition.is_some_and(|edition| finished.has(&stream, &edition, reached)) {
            continue;
        }
        // A damaged one is never collected, and the list of sessions says so.
        let last = match sessions.trace(&key) {
            Ok(trace) => {
                // The note of finished journals can be gone. What was collected
                // tells by itself whether any step came after it.
                let session = Session {
                    seat: &place.seat,
                    key: &key,
                    items: &trace.items,
                    inherited: trace.inherited,
                    parent: None,
                    source: &|item, part| trace.source(item, part),
                };
                let after = reached.map(|last| last.position);
                let more = session.pages(after, 1).next().is_some();
                trace.items.last().map(|item| item.at).filter(|_| more)
            }
            Err(StoreError::Damaged { .. } | StoreError::Newer { .. }) => None,
            Err(cause) => return nothing(unread(&cause)),
        };
        if last.is_some_and(|at| Wall.now().0.saturating_sub(at.0) > LATE_MS) {
            let why = "the collection for training is behind the conversations. The next one brings it up to date";
            return Some(why.into());
        }
    }
    None
}

/// A session that is open brings its lines over at least once in this time.
const LATE_MS: u64 = 10 * 60 * 1000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_journal_that_was_read_half_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let reached = |position| {
            Some(Reached {
                position,
                // Long after the last line, as in a later start.
                recorded: psys_types::At(u64::MAX),
            })
        };
        let mut finished = Finished::at(dir.path());
        // The store has the first page and nothing says that it was the last.
        assert!(!finished.has("s", "1/5", reached(128)));
        finished.note("s".into(), "1/5".into(), Some(300));
        finished.save();
        let again = Finished::at(dir.path());
        assert!(again.has("s", "1/5", reached(300)));
        // A store from an older backup, and a journal that went on.
        assert!(!again.has("s", "1/5", reached(128)));
        assert!(!again.has("s", "1/6", reached(300)));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_rating_is_good_or_bad_with_a_few_words() {
        let args = |words: &[&str]| words.iter().map(|w| (*w).into()).collect::<Vec<String>>();
        let rating = parse(&args(&[
            "feedback",
            "bad",
            "too",
            "long",
            "--session",
            "s1",
        ]));
        let expected = Rating {
            good: false,
            reason: Some("too long".into()),
            session: Some("s1".into()),
            sessions: None,
        };
        assert_eq!(rating, Ok(expected));
        assert!(
            parse(&args(&["feedback", "good"]))
                .unwrap()
                .reason
                .is_none()
        );
        for wrong in [
            &["feedback"][..],
            &["feedback", "fine"],
            &["feedback", "good", "--session"],
            &["feedback", "good", "--what"],
        ] {
            assert_eq!(parse(&args(wrong)), Err(USAGE), "{wrong:?}");
        }
    }
}
