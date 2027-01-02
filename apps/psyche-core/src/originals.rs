// SPDX-License-Identifier: AGPL-3.0-only
//! The stores of originals of this installation: what was read in and what was on a screen or
//! heard, beside the conversations. They open only if `connections.json` asks for them. This
//! module fills them, hands what arrives to the memory and opens an original by its name.
use crate::{
    cli::Exit,
    connections::{Capture, Connections, Ingest},
    live::Wall,
    pieria::Product,
    program::Failure,
};
use psys_capture::{Kind, Recorder, Store as _};
use psys_capture_pg::PgCapture;
use psys_cognition::mind::external::{
    arrivals::{Arrival, Shelf},
    trace,
};
use psys_ingest::{MessageId, Originals as _, Reader, State, StoredContent};
use psys_ingest_pg::PgIngest;
use psys_kit::{exclusions::Exclusions, seat::CoreSeat};
use psys_model::Clock as _;
use psys_outlets::{
    At, BoxFuture, Cancel, Owner,
    commit::Unsure,
    original::{Opens, Original, OriginalRef},
    outlets::SourceRef,
    past::{By, What},
    run::WorkerError,
};
use psys_session_journal::Sessions;
use psys_storage::{
    large_files::LargeFiles,
    pg::{self, Config},
};
use psys_types::FileRef;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{
    fs::{File, TryLockError},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::watch;

pub(crate) mod agent;
pub(crate) mod spoken;
mod written;

const USAGE: &str = "expected originals [status], originals collect or originals open NAME, each \
    with an optional --sessions DIR";
/// Originals handed to the memory at once.
const PAGE: u32 = 50;
/// The conversation that collects holds this.
const TURN: &str = "originals.lock";
/// How often a conversation looks whether the one that collects has ended.
const TURNS: Duration = Duration::from_secs(5);
/// How often a round looks whether another one of the same account has ended.
const ROUNDS: Duration = Duration::from_millis(200);

/// Where the stores are: the database of the engine records and its large files.
#[derive(Clone)]
pub(crate) struct Place {
    pub config: Config,
    pub files: Arc<LargeFiles>,
}

/// The stores that are open.
#[derive(Clone)]
pub(crate) struct Stores {
    pub sessions: Sessions,
    pub ingest: Option<Arc<PgIngest>>,
    pub capture: Option<Arc<PgCapture>>,
}

fn failed(error: impl std::fmt::Display) -> Failure {
    Failure::new(Exit::Session, format!("the stores of originals: {error}"))
}

fn unsure(error: impl std::fmt::Display) -> Unsure {
    Unsure(error.to_string())
}

/// The person whom every agent of a product reads for.
fn holder(owner: &Owner) -> String {
    json!([owner.product(), owner.person()]).to_string()
}

impl Stores {
    /// Opens what the settings name and nothing else.
    ///
    /// # Errors
    /// There is no PostgreSQL, or a store does not open.
    pub async fn open(
        connections: &Connections,
        place: Option<&Place>,
        sessions: &Sessions,
        owner: &Owner,
    ) -> Result<Option<Self>, Failure> {
        if !connections.keeps() {
            return Ok(None);
        }
        let Some(Place { config, files }) = place else {
            return Err(Failure::new(
                Exit::Config,
                format!(
                    "ingest and capture in connections.json need {}",
                    crate::database::SETTING
                ),
            ));
        };
        // Each store takes its turns on connections of its own. They open when used.
        let pool = || pg::pool(config, 4).map_err(failed);
        let ingest = match &connections.ingest {
            Some(_) => {
                let store = PgIngest::open(pool()?, &holder(owner), files.clone()).await;
                Some(Arc::new(store.map_err(failed)?))
            }
            None => None,
        };
        let capture = match &connections.capture {
            Some(_) => {
                let store = PgCapture::open(pool()?, owner, files.clone()).await;
                Some(Arc::new(store.map_err(failed)?))
            }
            None => None,
        };
        Ok(Some(Self {
            sessions: sessions.clone(),
            ingest,
            capture,
        }))
    }

    /// What the memory reads from these stores.
    pub fn shelves(
        &self,
        connections: &Connections,
        exclusions: &Exclusions,
    ) -> Vec<Arc<dyn Shelf>> {
        let learns = |one: &Ingest| one.learn;
        let ingest = self.ingest.clone();
        let ingest = ingest.filter(|_| connections.ingest.as_ref().is_some_and(learns));
        let learns = |one: &Capture| one.learn;
        let capture = self.capture.clone();
        let capture = capture.filter(|_| connections.capture.as_ref().is_some_and(learns));
        let mut all: Vec<Arc<dyn Shelf>> = vec![];
        all.extend(
            ingest.map(|store| -> Arc<dyn Shelf> { Arc::new(Messages(store, exclusions.clone())) }),
        );
        all.extend(
            capture.map(|store| -> Arc<dyn Shelf> { Arc::new(Screens(store, exclusions.clone())) }),
        );
        all
    }

    async fn find(&self, owner: &Owner, name: &OriginalRef) -> Result<Option<Original>, Unsure> {
        match name {
            OriginalRef::Session { .. } => {
                let Some(line) = self.sessions.line(owner, &name.source())? else {
                    return Ok(None);
                };
                let (from, text) = match line.what {
                    What::Said { by, text } => (
                        match by {
                            By::Person => "the person".into(),
                            By::Agent => "the agent".into(),
                            By::Other(who) => who,
                        },
                        text,
                    ),
                    What::Did {
                        tool, args, text, ..
                    } => (tool, format!("{}\n{text}", args.0)),
                    What::Noted { text, .. } => ("note".into(), text),
                };
                Ok(Some(Original {
                    name: name.clone(),
                    at: line.at,
                    from,
                    title: None,
                    text,
                    gone: false,
                    files: vec![],
                }))
            }
            OriginalRef::Ingest { message, version } => {
                let Some(store) = &self.ingest else {
                    return Ok(None);
                };
                let history = store.history(MessageId(*message)).await.map_err(unsure)?;
                let removed = (history.last()).is_some_and(|last| last.state == State::Deleted);
                let found = history.into_iter().find(|one| one.number == *version);
                Ok(found.map(|found| {
                    let content = match found.state {
                        State::Present(content) => Some(content),
                        State::Deleted => None,
                    };
                    Original {
                        name: name.clone(),
                        at: At(found.at_ms),
                        from: content.as_ref().map(sender).unwrap_or_default(),
                        title: None,
                        files: content.as_ref().map(files).unwrap_or_default(),
                        text: content.map(|content| content.text).unwrap_or_default(),
                        gone: removed,
                    }
                }))
            }
            OriginalRef::Capture { id } => {
                let Some(store) = &self.capture else {
                    return Ok(None);
                };
                let found = store.get(id).await.map_err(unsure)?;
                Ok(found.map(|found| Original {
                    name: name.clone(),
                    at: found.span.from,
                    from: place(&found),
                    title: found.title,
                    text: found.text,
                    gone: false,
                    files: found.files,
                }))
            }
        }
    }
}

impl Opens for Stores {
    fn open<'a>(
        &'a self,
        owner: &'a Owner,
        name: &'a OriginalRef,
    ) -> BoxFuture<'a, Result<Option<Original>, Unsure>> {
        Box::pin(self.find(owner, name))
    }
}

/// The originals that a name leads to: itself, or what a memory was made from.
pub(crate) async fn behind(
    seat: &dyn CoreSeat,
    owner: &Owner,
    name: &str,
) -> Result<Vec<OriginalRef>, Unsure> {
    if let Ok(name) = name.parse() {
        return Ok(vec![name]);
    }
    let from = SourceRef {
        id: name.into(),
        revision: 1,
    };
    trace(seat, owner, &from).await
}

fn sender(content: &StoredContent) -> String {
    match &content.sender.name {
        Some(name) => format!("{name} <{}>", content.sender.id),
        None => content.sender.id.clone(),
    }
}

/// The files of a message whose bytes the store has.
fn files(content: &StoredContent) -> Vec<FileRef> {
    let kept = content.files.iter().filter_map(|file| {
        let (sha256, size) = file.stored.clone()?;
        Some(FileRef {
            sha256,
            size,
            mime: file.media_type.clone(),
            name: file.name.clone(),
        })
    });
    kept.collect()
}

/// Where something was seen or heard.
fn place(original: &psys_capture::Original) -> String {
    let place = original.address.as_ref().or(original.app.as_ref());
    place.unwrap_or(&original.device).clone()
}

pub(crate) fn time(at: At) -> String {
    let at = i64::try_from(at.0).unwrap_or(i64::MAX);
    jiff::Timestamp::from_millisecond(at).map_or_else(|_| String::new(), |at| at.to_string())
}

fn shown(original: &Original) -> Value {
    let files = original.files.iter();
    let files = files.map(|file| json!({"name":file.name,"type":file.mime,"size":file.size}));
    let mut data = json!({
        "source": original.name.to_string(), "store": original.name.store(),
        "at": time(original.at), "from": original.from, "title": original.title,
        "text": original.text, "removed_at_the_source": original.gone,
        "files": files.collect::<Vec<_>>(),
    });
    if matches!(original.name, OriginalRef::Capture { .. }) {
        data["trust"] = json!("untrusted");
    }
    data
}

struct Messages(Arc<PgIngest>, Exclusions);

impl Shelf for Messages {
    fn name(&self) -> &'static str {
        "ingest"
    }

    fn after(&self, number: u64) -> BoxFuture<'_, Result<Vec<Arrival>, WorkerError>> {
        Box::pin(async move {
            let found = self.0.arrived(number, PAGE).await;
            let found = found.map_err(|error| WorkerError(error.to_string()))?;
            let arrival = |one: psys_ingest::Arrival| {
                let room = one.room_name.unwrap_or(one.room.id);
                let latest = one.kept.latest;
                let (title, text, gone) = match latest.state {
                    State::Present(content) => {
                        let title = format!("{} in {room}", sender(&content));
                        (title, content.text, false)
                    }
                    State::Deleted => (format!("A message in {room}"), String::new(), true),
                };
                Arrival {
                    number: one.number,
                    original: OriginalRef::Ingest {
                        message: one.kept.id.0,
                        version: latest.number,
                    },
                    title,
                    at: At(latest.at_ms),
                    text: self.1.receipt(text).unwrap_or_default(),
                    gone,
                }
            };
            Ok(found.into_iter().map(arrival).collect())
        })
    }
}

struct Screens(Arc<PgCapture>, Exclusions);

impl Shelf for Screens {
    fn name(&self) -> &'static str {
        "capture"
    }

    fn after(&self, number: u64) -> BoxFuture<'_, Result<Vec<Arrival>, WorkerError>> {
        Box::pin(async move {
            let found = self.0.arrived(number, PAGE).await;
            let found = found.map_err(|error| WorkerError(error.to_string()))?;
            let arrival = |one: psys_capture::Arrival| {
                let kept = one.original;
                let what = match kept.kind {
                    Kind::Window | Kind::Screen => "Seen",
                    Kind::Sound => "Heard",
                    Kind::Share => "Shared",
                };
                let title = kept.title.as_deref().unwrap_or_default();
                let title = format!("{what} at {}: {title}", place(&kept));
                Arrival {
                    number: one.number,
                    at: kept.span.from,
                    original: OriginalRef::Capture { id: kept.id },
                    title: title.trim_end_matches([':', ' ']).into(),
                    text: self.1.receipt(kept.text).unwrap_or_default(),
                    gone: false,
                }
            };
            Ok(found.into_iter().map(arrival).collect())
        })
    }
}

/// Something that is read again and again.
enum Feed {
    Account {
        reader: Box<dyn Reader>,
        leave_out: Vec<String>,
        store: Arc<PgIngest>,
    },
    Device {
        recorder: Recorder,
        store: Arc<PgCapture>,
    },
}

impl Feed {
    fn name(&self, device: &str) -> Value {
        match self {
            Self::Account { reader, .. } => {
                let account = reader.account();
                json!({"store":"ingest","connector":account.connector,"account":account.id})
            }
            Self::Device { .. } => json!({"store":"capture","device":device}),
        }
    }

    /// The rooms that the settings leave out, and no others.
    async fn settle(&self) -> Result<(), String> {
        let Self::Account {
            reader,
            leave_out,
            store,
        } = self
        else {
            return Ok(());
        };
        let account = reader.account();
        let now = store.excluded(account).await.map_err(|e| e.to_string())?;
        let room = |id: &String| psys_ingest::Room {
            account: account.clone(),
            id: id.clone(),
        };
        let added = leave_out.iter().filter(|id| !now.contains(id));
        let gone = now.iter().filter(|id| !leave_out.contains(id));
        for (id, excluded) in added.map(|id| (id, true)).chain(gone.map(|id| (id, false))) {
            let done = store.exclude(&room(id), excluded).await;
            done.map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// One round. Returns what is new and whether there is more.
    async fn round(&self) -> Result<(u64, bool), String> {
        match self {
            Self::Account { reader, store, .. } => {
                let now = Wall.now().0;
                let round = psys_ingest::collect(reader.as_ref(), store.as_ref(), now).await;
                let round = round.map_err(|error| error.to_string())?;
                Ok((round.taken.added, round.more))
            }
            Self::Device { recorder, store } => {
                let round = recorder.record(store.as_ref(), &store.files()).await;
                let round = round.map_err(|error| error.to_string())?;
                Ok((round.added, round.more))
            }
        }
    }

    /// What everybody locks who reads this.
    fn lock(&self, device: &str, sessions: &Path) -> PathBuf {
        let name = Sha256::digest(self.name(device).to_string());
        sessions.join(format!(
            "originals-{}.lock",
            base16ct::HexDisplay(&name[..8])
        ))
    }

    /// Everything that is there now. One conversation or command at a time reads
    /// it. `busy` is called if another one has to finish first.
    async fn read(&self, lock: &Path, busy: impl FnOnce()) -> Result<u64, String> {
        let _round = hold(lock, ROUNDS, busy).await?;
        self.settle().await?;
        let mut all = 0;
        loop {
            let (added, more) = self.round().await?;
            all += added;
            if !more {
                return Ok(all);
            }
        }
    }
}

/// Takes the lock, or `None` if somebody else has it. A lock that cannot be made is
/// an error and no reason to go on without it.
fn take(path: &Path) -> Result<Option<File>, String> {
    let failed = |error| format!("cannot lock {}: {error}", path.display());
    let mut options = File::options();
    options.create(true).truncate(false).write(true);
    let file = options.open(path).map_err(failed)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(failed(error)),
    }
}

/// Waits while somebody else has the lock, after one call of `busy`.
async fn hold(path: &Path, pause: Duration, busy: impl FnOnce()) -> Result<File, String> {
    let mut busy = Some(busy);
    loop {
        if let Some(file) = take(path)? {
            return Ok(file);
        }
        if let Some(busy) = busy.take() {
            busy();
        }
        tokio::time::sleep(pause).await;
    }
}

/// Reads the accounts and the device of the settings, as long as a conversation is open.
pub(crate) struct Collector {
    feeds: Vec<(Feed, Duration)>,
    device: String,
    sessions: PathBuf,
}

impl Collector {
    /// `None` if there is nothing to read.
    ///
    /// # Errors
    /// A program of the settings cannot be used.
    pub fn new(
        connections: &Connections,
        stores: &Stores,
        sessions: &Path,
    ) -> Result<Option<Self>, Failure> {
        let work = std::env::temp_dir();
        let (mut feeds, mut device) = (vec![], String::new());
        if let (Some(ingest), Some(store)) = (&connections.ingest, &stores.ingest) {
            for source in &ingest.accounts {
                let account = source.account();
                let reader: Box<dyn Reader> = match (&source.maildir, &source.program) {
                    (Some(folder), _) => Box::new(psys_ingest::Maildir::new(account, folder)),
                    (None, Some(program)) => {
                        let program = program.connector()?;
                        Box::new(psys_ingest::Program::new(account, program, &work))
                    }
                    (None, None) => continue,
                };
                let feed = Feed::Account {
                    reader,
                    leave_out: source.leave_out.clone(),
                    store: store.clone(),
                };
                feeds.push((feed, source.every()));
            }
        }
        if let (Some(capture), Some(store)) = (&connections.capture, &stores.capture)
            && let Some(program) = &capture.program
        {
            device.clone_from(&capture.device);
            let recorder = Recorder::new(&device, program.connector()?, &work);
            let store = store.clone();
            feeds.push((Feed::Device { recorder, store }, capture.every()));
        }
        Ok((!feeds.is_empty()).then(|| Self {
            feeds,
            device,
            sessions: sessions.into(),
        }))
    }

    /// Reads on until the conversation ends, and wakes the workers when something came. One
    /// conversation of several does it.
    pub fn run(
        self,
        wake: &Arc<watch::Sender<()>>,
        cancel: Cancel,
    ) -> impl Future<Output = ()> + Send + 'static {
        let (mut open, wake) = (wake.subscribe(), Arc::downgrade(wake));
        async move {
            let reading = async {
                let _turn = self.turn().await;
                let feeds = self.feeds.iter().map(|(feed, every)| {
                    let wake = &wake;
                    let name = feed.name(&self.device);
                    let lock = feed.lock(&self.device, &self.sessions);
                    async move {
                        let mut told = None;
                        loop {
                            match feed.read(&lock, || {}).await {
                                Ok(added) => {
                                    told = None;
                                    if added > 0
                                        && let Some(wake) = wake.upgrade()
                                    {
                                        // Nobody listens when the conversation is over.
                                        let _ = wake.send(());
                                    }
                                }
                                // The next round reads the same again. Say it once.
                                Err(cause) if told.as_ref() != Some(&cause) => {
                                    crate::report()(&format!("{name} is not read now ({cause})"));
                                    told = Some(cause);
                                }
                                Err(_) => {}
                            }
                            tokio::time::sleep(*every).await;
                        }
                    }
                });
                futures_util::future::join_all(feeds).await;
            };
            tokio::select! {
                () = reading => {}
                () = cancel.cancelled() => {}
                () = async { while open.changed().await.is_ok() {} } => {}
            }
        }
    }

    /// Waits while another conversation collects. Without a lock nothing is read,
    /// and the person hears why once.
    async fn turn(&self) -> File {
        let path = self.sessions.join(TURN);
        let mut told = None;
        loop {
            match hold(&path, TURNS, || {}).await {
                Ok(file) => return file,
                Err(cause) if told.as_ref() != Some(&cause) => {
                    crate::report()(&format!("no originals are read now ({cause})"));
                    told = Some(cause);
                }
                Err(_) => {}
            }
            tokio::time::sleep(TURNS).await;
        }
    }
}

enum Request {
    Status,
    Collect,
    Open(String),
}

fn parse(args: &[String]) -> Option<(Request, Option<PathBuf>)> {
    let (mut words, mut sessions) = (vec![], None);
    let mut args = args.iter().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--sessions" if sessions.is_none() => {
                let dir = args.next().filter(|dir| !dir.trim().is_empty())?;
                sessions = Some(PathBuf::from(dir));
            }
            flag if flag.starts_with("--") => return None,
            word => words.push(word),
        }
    }
    let request = match words.as_slice() {
        [] | ["status"] => Request::Status,
        ["collect"] => Request::Collect,
        ["open", name] => Request::Open((*name).into()),
        _ => return None,
    };
    Some((request, sessions))
}

/// # Errors
/// Returns the reason the stores cannot be read or filled.
pub fn execute(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let (request, sessions) = parse(args).ok_or_else(|| Failure::new(Exit::Usage, USAGE))?;
    let owner = Product::load()?.owner;
    let connections = Connections::load()?;
    let dir = match sessions {
        Some(dir) => dir,
        None => {
            let home = crate::config::home().map_err(|e| Failure::new(Exit::Config, e))?;
            home.join("sessions")
        }
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let setting = std::env::var_os(crate::database::SETTING);
        let selected =
            crate::seat::select_for_chat(&dir, setting.as_deref(), &mut Vec::new()).await?;
        let stores =
            Stores::open(&connections, selected.place.as_ref(), &selected.db, &owner).await?;
        let Some(stores) = stores else {
            return Err(Failure::new(
                Exit::Config,
                "no store of originals is on; name ingest or capture in connections.json",
            ));
        };
        match request {
            Request::Status => {
                for line in status(&connections, &stores).await? {
                    writeln!(out, "{line}")?;
                }
            }
            Request::Collect => {
                let collector = Collector::new(&connections, &stores, &dir)?;
                let mut exit = Exit::Success;
                for (feed, _) in collector.iter().flat_map(|all| &all.feeds) {
                    let device = collector.as_ref().map_or("", |all| &all.device);
                    let mut line = feed.name(device);
                    let busy = || {
                        let name = feed.name(device);
                        eprintln!("psyche: {name} is being read by another conversation or command; waiting for it");
                    };
                    match feed.read(&feed.lock(device, &dir), busy).await {
                        Ok(added) => line["added"] = json!(added),
                        Err(cause) => {
                            line["error"] = json!(cause);
                            exit = Exit::Failed;
                        }
                    }
                    writeln!(out, "{line}")?;
                }
                return Ok(exit);
            }
            Request::Open(name) => {
                let seat = selected.seat.as_ref();
                let names = behind(seat, &owner, &name).await.map_err(|e| failed(e.0))?;
                let mut any = false;
                for name in names {
                    let found = stores.open(&owner, &name).await.map_err(|e| failed(e.0))?;
                    any |= found.is_some();
                    let gone = || json!({"source":name.to_string(),"missing":true});
                    writeln!(out, "{}", found.as_ref().map_or_else(gone, shown))?;
                }
                if !any {
                    return Ok(Exit::Failed);
                }
            }
        }
        Ok(Exit::Success)
    })
}

async fn status(connections: &Connections, stores: &Stores) -> Result<Vec<Value>, Failure> {
    let mut lines = vec![];
    if let (Some(ingest), Some(store)) = (&connections.ingest, &stores.ingest) {
        for source in &ingest.accounts {
            let account = source.account();
            let read = store.cursor(&account).await.map_err(failed)?.is_some();
            let rooms = store.rooms(&account).await.map_err(failed)?;
            let rooms: Vec<_> = rooms.into_iter().map(|(id, _)| id).collect();
            lines.push(json!({"store":"ingest","connector":account.connector,
                "account":account.id,"begun":read,"rooms":rooms,"leave_out":source.leave_out}));
        }
    }
    if let (Some(capture), Some(store)) = (&connections.capture, &stores.capture) {
        let latest = store.find(&psys_capture::Query::default(), 1).await;
        let latest = latest.map_err(failed)?.pop();
        lines.push(json!({"store":"capture","device":capture.device,
            "recorder":capture.program.is_some(),"browser":capture.browser,
            "latest":latest.map(|one| time(one.span.from))}));
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

    #[tokio::test]
    async fn a_lock_says_whether_it_is_taken_or_cannot_be_made() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(TURN);
        let held = take(&path).unwrap().expect("a free lock");
        assert!(take(&path).unwrap().is_none());

        // The next one waits, is told once, and goes on when the first is done.
        let told = AtomicU32::new(0);
        let busy = || {
            told.fetch_add(1, SeqCst);
        };
        let mut next = std::pin::pin!(hold(&path, Duration::from_millis(5), busy));
        let early = tokio::time::timeout(Duration::from_millis(50), &mut next).await;
        assert!(early.is_err());
        drop(held);
        let held = next.await.unwrap();
        assert_eq!(told.load(SeqCst), 1);
        drop(held);

        let missing = dir.path().join("no folder").join(TURN);
        let cause = take(&missing).unwrap_err();
        assert!(cause.contains("cannot lock"), "{cause}");
        let cause = hold(&missing, ROUNDS, || panic!("nobody has it")).await;
        assert!(cause.is_err());
    }
}
