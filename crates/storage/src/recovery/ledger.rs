// SPDX-License-Identifier: AGPL-3.0-only
//! The core keeps this file and its latest checkpoint outside every restore set.
//! A reservation without a receipt is as final as a delivery, and never read as one.
use super::{Error, Result, digest};
use crate::large_files::Sha256;
use base16ct::lower::{decode_vec, encode_string};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    ops::Deref,
    os::unix::fs::MetadataExt as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio_postgres::Client;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    pub ledger: Uuid,
    pub head: Sha256,
}

#[derive(Clone, Debug)]
pub struct Ledger {
    file: PathBuf,
    id: Uuid,
    floor: Arc<Mutex<Sha256>>,
    /// What the verified log says, as long as the file is the one that was read.
    /// Only the holder of the file lock takes it or puts it back.
    read: Arc<Mutex<Option<(Stamp, State)>>>,
    checkpoint: Option<PathBuf>,
}

/// Every event makes the log longer and moves the witness, which is compared each
/// time. The times also show most changes by hand, such as an edit in place. Two
/// within one tick of the file clock look like one, until the next start.
#[derive(Debug, PartialEq, Eq)]
struct Stamp([i64; 4], u64, u64, u64);

impl Stamp {
    fn of(file: &File) -> io::Result<Self> {
        let m = file.metadata()?;
        let times = [m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()];
        Ok(Self(times, m.len(), m.dev(), m.ino()))
    }
}

/// The format of a new `attempt` line. A reader that does not know a line's format
/// sends nothing, because the line may speak of any delivery.
const FORMAT: &str = "2";
/// The format before a failure said when to try again. Its lines stay readable.
const FIRST_FORMAT: &str = "1";

/// Where one attempt of a delivery stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Somebody allowed this attempt although an earlier one may have arrived.
    Planned,
    /// Begun, and no end is recorded.
    Dispatching,
    /// It may have arrived. An old `start` line says no more than this.
    Uncertain,
    /// It arrived, with the sender's words for the proof.
    Delivered(String),
    /// It certainly did not arrive. `retry_ms` is the time from when another attempt
    /// may go out, and `None` is final. 0 sets no time, as in every line of the
    /// first format. The ledger has no clock, so whoever sends keeps to it.
    Failed { retry_ms: Option<u64> },
}

impl Stage {
    fn parse(format: &str, name: &str, more: &[&str]) -> Result<Self> {
        Ok(match (name, more) {
            ("planned", []) => Self::Planned,
            ("dispatching", []) => Self::Dispatching,
            ("uncertain", []) => Self::Uncertain,
            ("delivered", [proof]) => Self::Delivered(decode(proof)?),
            ("failed", []) if format == FIRST_FORMAT => Self::Failed { retry_ms: Some(0) },
            ("failed", ["never"]) if format == FORMAT => Self::Failed { retry_ms: None },
            ("failed", [at]) if format == FORMAT => Self::Failed {
                retry_ms: Some(at.parse().map_err(|_| Error::Ledger)?),
            },
            _ => return Err(Error::Ledger),
        })
    }

    fn line(&self) -> String {
        match self {
            Self::Planned => "planned".into(),
            Self::Dispatching => "dispatching".into(),
            Self::Uncertain => "uncertain".into(),
            Self::Delivered(proof) => format!("delivered\t{}", encode_string(proof.as_bytes())),
            Self::Failed { retry_ms: None } => "failed\tnever".into(),
            Self::Failed { retry_ms: Some(at) } => format!("failed\t{at}"),
        }
    }
}

/// A review is specific to one restore, even when restoring the same set twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Review(pub(super) Uuid);

pub(crate) struct Seal {
    pub hash: Sha256,
    pub cursors: Vec<(String, i64)>,
}

struct LedgerFile(File);

impl Drop for LedgerFile {
    fn drop(&mut self) {
        // A concurrent Git child can retain the open file description until
        // exec. Release the lock at the end of this operation, even then.
        let _ = self.0.unlock();
    }
}

pub(crate) struct Locked {
    file: LedgerFile,
    witness: PathBuf,
    floor: Arc<Mutex<Sha256>>,
    read: Arc<Mutex<Option<(Stamp, State)>>>,
    checkpoint: Option<PathBuf>,
    /// Whether an event may be in the file and not in `state`.
    torn: bool,
    state: State,
}

/// Everything the events of a log say together.
#[derive(Debug)]
pub(crate) struct State {
    head: Sha256,
    previous: Sha256,
    last_change: Sha256,
    pub policies: BTreeMap<(String, String), String>,
    pub changed_since_restore: bool,
    pub publication: Option<Sha256>,
    pub withdrawals: Vec<(String, String)>,
    pub seals: HashSet<Sha256>,
    pub cursors: BTreeMap<String, i64>,
    attempts: HashMap<Sha256, BTreeMap<u32, Stage>>,
    /// The first format of an attempt that this version cannot read.
    unknown: Option<String>,
    pub review: Option<Review>,
}

impl Deref for Locked {
    type Target = State;
    fn deref(&self) -> &State {
        &self.state
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        // The file is still locked here, so this stamp belongs to this state.
        if !self.torn
            && let Ok(stamp) = Stamp::of(&self.file.0)
            && let Ok(mut read) = self.read.lock()
        {
            let empty = State::new(self.state.head);
            *read = Some((stamp, std::mem::replace(&mut self.state, empty)));
        }
    }
}

fn decode(s: &str) -> Result<String> {
    String::from_utf8(decode_vec(s).map_err(|_| Error::Ledger)?).map_err(|_| Error::Ledger)
}

fn chain(previous: Sha256, entry: &str) -> Sha256 {
    digest(format!("{previous}\t{entry}").as_bytes())
}

// A whole, correctly checksummed suffix can disappear too. Keep the last
// acknowledged head in its own durable file. The host checkpoint additionally
// catches a rollback of the entire directory across a restart.
fn publish(path: &Path, head: Sha256) -> io::Result<()> {
    let temp = path.with_extension(Uuid::new_v4().to_string());
    let mut f = File::create_new(&temp)?;
    f.write_all(&head.0)?;
    f.sync_all()?;
    std::fs::rename(temp, path)?;
    File::open(path.parent().unwrap())?.sync_all()
}

impl State {
    fn new(head: Sha256) -> Self {
        Self {
            head,
            previous: head,
            last_change: head,
            policies: BTreeMap::new(),
            changed_since_restore: false,
            publication: None,
            withdrawals: Vec::new(),
            seals: HashSet::new(),
            cursors: BTreeMap::new(),
            attempts: HashMap::new(),
            unknown: None,
            review: None,
        }
    }

    /// Take in the next event, whether it is read back or was just written.
    fn apply(&mut self, event: &str) -> Result<()> {
        self.previous = self.head;
        self.head = chain(self.head, event);
        if !event.starts_with("restore\t") {
            self.last_change = self.head;
        }
        match event.split('\t').collect::<Vec<_>>().as_slice() {
            ["backup", value, seats @ ..] => {
                self.seals.insert(value.parse().map_err(|_| Error::Ledger)?);
                for item in seats {
                    let (name, cursor) = item.split_once(':').ok_or(Error::Ledger)?;
                    let name = decode(name)?;
                    let cursor = cursor.parse().map_err(|_| Error::Ledger)?;
                    self.changed_since_restore |=
                        self.cursors.get(&name).is_none_or(|last| cursor > *last);
                    reserve(&mut self.cursors, name, cursor);
                }
            }
            // What earlier versions kept to clean the Git history after a
            // withdrawal. It is not rewritten any more.
            ["blob", _, _, _, _, _] => {}
            ["forget", seat, id] => {
                let (name, source) = (decode(seat)?, decode(id)?);
                let cursor = source
                    .strip_prefix("record:")
                    .map(str::parse)
                    .transpose()
                    .map_err(|_| Error::Ledger)?
                    .unwrap_or(0);
                reserve(&mut self.cursors, name.clone(), cursor);
                self.changed_since_restore = true;
                self.withdrawals.push((name, source));
            }
            // Written before attempts had numbers. Nobody recorded how it ended.
            ["start", key] => {
                let key = key.parse().map_err(|_| Error::Ledger)?;
                self.attempts
                    .entry(key)
                    .or_default()
                    .insert(1, Stage::Uncertain);
            }
            [
                "attempt",
                format @ (FIRST_FORMAT | FORMAT),
                key,
                number,
                stage,
                more @ ..,
            ] => {
                let key = key.parse().map_err(|_| Error::Ledger)?;
                let number = number.parse().map_err(|_| Error::Ledger)?;
                let stage = Stage::parse(format, stage, more)?;
                self.attempts.entry(key).or_default().insert(number, stage);
            }
            // Everything else in this ledger stays readable.
            ["attempt", format, ..] => {
                self.unknown.get_or_insert_with(|| format.to_string());
            }
            ["exclude", seat, owner, kinds] => {
                self.changed_since_restore = true;
                self.policies
                    .insert((decode(seat)?, decode(owner)?), decode(kinds)?);
            }
            ["restore", id, receipt @ ..] => {
                self.changed_since_restore = false;
                self.review = Some(Review(id.parse().map_err(|_| Error::Ledger)?));
                self.publication = match receipt {
                    [] => None,
                    [hash] => Some(hash.parse().map_err(|_| Error::Ledger)?),
                    _ => return Err(Error::Ledger),
                };
            }
            ["confirm", id] if self.review.is_some_and(|r| r.0.to_string() == *id) => {
                self.review = None
            }
            _ => return Err(Error::Ledger),
        }
        Ok(())
    }

    /// The attempt that arrived, or else the newest one.
    fn standing(&self, key: Sha256) -> Result<Option<(u32, &Stage)>> {
        if let Some(format) = &self.unknown {
            return Err(Error::Format(format.clone()));
        }
        let Some(attempts) = self.attempts.get(&key) else {
            return Ok(None);
        };
        let arrived = |stage: &Stage| matches!(stage, Stage::Delivered(_));
        let found = attempts.iter().find(|(_, stage)| arrived(stage));
        Ok(found
            .or_else(|| attempts.last_key_value())
            .map(|(number, stage)| (*number, stage)))
    }
}

impl Locked {
    /// Reserve the next attempt at the act `key` and return its number.
    fn start(&mut self, key: &str) -> Result<u32> {
        let key = digest(key.as_bytes());
        let number = match self.standing(key)? {
            None => 1,
            Some((last, Stage::Failed { retry_ms: Some(_) })) => last.saturating_add(1),
            Some((number, _)) => number,
        };
        self.begin(key, number)?;
        Ok(number)
    }

    fn begin(&mut self, key: Sha256, number: u32) -> Result<()> {
        let free = match self.standing(key)? {
            None => number > 0,
            Some((last, Stage::Failed { retry_ms: Some(_) })) => number > last,
            Some((planned, Stage::Planned)) => number >= planned,
            Some((_, Stage::Delivered(_))) => return Err(Error::AlreadyDelivered),
            Some((_, Stage::Dispatching | Stage::Uncertain | Stage::Failed { retry_ms: None })) => {
                false
            }
        };
        if !free {
            return Err(Error::AlreadyStarted);
        }
        self.write(key, number, &Stage::Dispatching)
    }

    /// Record the end of an attempt. Each says more than the one before it, so
    /// news that comes late or twice changes nothing.
    fn settle(&mut self, key: Sha256, number: u32, stage: Stage) -> Result<()> {
        self.standing(key)?;
        let old = self.attempts.get(&key).and_then(|all| all.get(&number));
        let news = match (old, &stage) {
            (_, Stage::Dispatching) => return Err(Error::AlreadyStarted),
            (None, _) => number > 0,
            (Some(Stage::Delivered(_)), _) | (Some(_), Stage::Planned) => false,
            (Some(old), Stage::Uncertain) => *old == Stage::Dispatching,
            // The first refusal stays, so that repeating it never moves its time.
            (Some(Stage::Failed { .. }), Stage::Failed { .. }) => false,
            (Some(old), _) => *old != stage,
        };
        if news {
            self.write(key, number, &stage)?;
        }
        Ok(())
    }

    fn write(&mut self, key: Sha256, number: u32, stage: &Stage) -> Result<()> {
        let line = stage.line();
        self.append(&format!("attempt\t{FORMAT}\t{key}\t{number}\t{line}"))
    }

    fn append(&mut self, entry: &str) -> Result<()> {
        let next = chain(self.head, entry);
        // After a failure nobody knows what is in the file. The next one reads it.
        self.torn = true;
        self.file
            .0
            .write_all(format!("{next}\t{entry}\n").as_bytes())?;
        self.file.0.sync_all()?;
        publish(&self.witness, next)?;
        if let Some(path) = &self.checkpoint {
            publish(path, next)?;
        }
        *self.floor.lock().map_err(|_| Error::Ledger)? = next;
        self.state.apply(entry)?;
        self.torn = false;
        Ok(())
    }

    // A later backup may still contain an independent record with this ID.
    // The restored branch must never allocate it again, even before a forget.
    pub fn seal(&mut self, seal: &Seal) -> Result<()> {
        let mut line = format!("backup\t{}", seal.hash);
        for (name, cursor) in &seal.cursors {
            line.push_str(&format!("\t{}:{cursor}", encode_string(name.as_bytes())));
        }
        self.append(&line)
    }

    pub fn confirm(&mut self, review: Review) -> Result<()> {
        if self.review != Some(review) {
            return Err(Error::ReviewRequired);
        }
        self.append(&format!("confirm\t{}", review.0))
    }

    pub fn pause(&mut self, review: Review, publication: Sha256) -> Result<()> {
        self.append(&format!("restore\t{}\t{publication}", review.0))
    }
}

fn reserve(cursors: &mut BTreeMap<String, i64>, name: String, cursor: i64) {
    let current = cursors.entry(name).or_default();
    *current = (*current).max(cursor);
}

const HEADER: &str = "psyche-recovery-v1\t";

fn header(ledger: Uuid) -> String {
    format!("{HEADER}{ledger}\n")
}

/// Put away a log whose first line was cut short, by a program that ended while it
/// made the log. No event can have followed it. Anything else stays as it is.
fn drop_unfinished(file: &Path) -> Result<()> {
    let stream = match File::open(file) {
        Ok(stream) => stream,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let whole = header(Uuid::nil()).len() as u64;
    if stream.metadata()?.len() >= whole {
        return Ok(());
    }
    stream.try_lock().map_err(|_| Error::Busy)?;
    let stream = LedgerFile(stream);
    // Another program may have replaced it before the lock.
    let (own, now) = (stream.0.metadata()?, std::fs::metadata(file)?);
    let text = std::fs::read(file)?;
    let id = text.get(HEADER.len()..).unwrap_or_default();
    let begun = HEADER
        .as_bytes()
        .starts_with(&text[..text.len().min(HEADER.len())])
        && id.iter().all(|c| c.is_ascii_hexdigit() || *c == b'-');
    if (own.dev(), own.ino()) == (now.dev(), now.ino()) && begun {
        std::fs::remove_file(file)?;
    }
    Ok(())
}

fn ledger_id(file: &Path) -> Result<Uuid> {
    BufReader::new(File::open(file).map_err(|_| Error::Ledger)?)
        .lines()
        .next()
        .ok_or(Error::Ledger)??
        .strip_prefix(HEADER)
        .and_then(|s| s.parse().ok())
        .ok_or(Error::Ledger)
}

impl Ledger {
    /// One new log per installation. Never create a replacement on open failure.
    pub fn create(folder: &Path) -> Result<Self> {
        let file = folder.join("recovery.log");
        let witness = folder.join("recovery.head");
        if witness.try_exists()? {
            return Err(Error::Ledger);
        }
        let ledger = Uuid::new_v4();
        let header = header(ledger);
        // The log gets its name with its whole first line, and never takes the
        // place of another one.
        let stage = file.with_extension(Uuid::new_v4().to_string());
        let mut stream = File::create_new(&stage)?;
        stream.write_all(header.as_bytes())?;
        stream.sync_all()?;
        let named = std::fs::hard_link(&stage, &file);
        std::fs::remove_file(stage)?;
        named?;
        publish(&witness, digest(header.as_bytes()))?;
        Ok(Self {
            file,
            id: ledger,
            checkpoint: None,
            floor: Arc::new(Mutex::new(digest(header.as_bytes()))),
            read: Arc::default(),
        })
    }

    /// Track every acknowledged event in an independently retained host file.
    /// All writers of this installation must use open_tracked on restart.
    pub fn create_tracked(folder: &Path, checkpoint: &Path) -> Result<Self> {
        if checkpoint.try_exists()? {
            return Err(Error::Ledger);
        }
        // Only an unenrolled, header-only ledger may finish first creation.
        // An installation that has ever recorded an event needs its own head.
        let file = folder.join("recovery.log");
        if !folder.join("recovery.head").try_exists()? {
            drop_unfinished(&file)?;
        }
        if !file.try_exists()? {
            Self::create(folder)?;
        }
        let stream = File::open(&file)?;
        stream.try_lock().map_err(|_| Error::Busy)?;
        let header = header(ledger_id(&file)?);
        if stream.metadata()?.len() != header.len() as u64
            || std::fs::read(file)? != header.as_bytes()
        {
            return Err(Error::Ledger);
        }
        let head = digest(header.as_bytes());
        let witness = folder.join("recovery.head");
        if witness.try_exists()? {
            if std::fs::read(witness)? != head.0 {
                return Err(Error::Ledger);
            }
        } else {
            publish(&witness, head)?;
        }
        // Never overwrite another enrollment, including a concurrent one.
        let stage = checkpoint.with_extension(Uuid::new_v4().to_string());
        publish(&stage, head)?;
        std::fs::hard_link(&stage, checkpoint)?;
        std::fs::remove_file(stage)?;
        File::open(checkpoint.parent().ok_or(Error::Ledger)?)?.sync_all()?;
        stream.unlock()?;
        Self::open_tracked(folder, checkpoint)
    }

    pub fn open_tracked(folder: &Path, checkpoint: &Path) -> Result<Self> {
        let file = folder.join("recovery.log");
        let id = ledger_id(&file)?;
        let head = std::fs::read(checkpoint).map_err(|_| Error::Ledger)?;
        let log = Self {
            file,
            id,
            floor: Arc::new(Mutex::new(Sha256(
                head.try_into().map_err(|_| Error::Ledger)?,
            ))),
            read: Arc::default(),
            checkpoint: Some(checkpoint.into()),
        };
        log.lock()?;
        Ok(log)
    }

    pub fn open(folder: &Path, floor: Checkpoint) -> Result<Self> {
        let log = Self {
            file: folder.join("recovery.log"),
            id: floor.ledger,
            checkpoint: None,
            floor: Arc::new(Mutex::new(floor.head)),
            read: Arc::default(),
        };
        log.lock()?;
        Ok(log)
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn checkpoint(&self) -> Result<Checkpoint> {
        Ok(Checkpoint {
            ledger: self.id(),
            head: self.lock()?.head,
        })
    }

    /// The latest event that restored data has to include. Read it before a
    /// restore. If it is still the same afterwards, nothing was missed and
    /// nobody has confirmed the review that the restore asks for. The restore's
    /// own event does not count.
    pub fn last_change(&self) -> Result<Sha256> {
        Ok(self.lock()?.last_change)
    }

    // A capture can finish just as a short withdrawal or delivery starts.
    // Wait only where the caller holds no database locks or transaction.
    pub(crate) async fn capture_lock(&self) -> Result<Locked> {
        for _ in 0..40 {
            match self.lock() {
                Err(Error::Busy) => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
                result => return result,
            }
        }
        Err(Error::Busy)
    }

    // Never block the executor waiting for a restore that also needs it.
    pub(crate) fn lock(&self) -> Result<Locked> {
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .open(&self.file)?;
        file.try_lock().map_err(|_| Error::Busy)?;
        let file = LedgerFile(file);
        let floor = *self.floor.lock().map_err(|_| Error::Ledger)?;
        let read = self.read.lock().map_err(|_| Error::Ledger)?.take();
        let (state, cut) = match read {
            Some((stamp, state)) if state.head == floor && stamp == Stamp::of(&file.0)? => {
                (state, None)
            }
            _ => self.load(&file.0, floor)?,
        };
        let (head, previous) = (state.head, state.previous);
        let witness = self.file.with_extension("head");
        let read_head = |path: &Path| std::fs::read(path).map_err(|_| Error::Ledger);
        let seen = read_head(&witness)?;
        let retained = self.checkpoint.as_deref().map(read_head).transpose()?;
        // A crash can leave either witness one append behind. Advance
        // only from the immediate parent of a fully validated log entry.
        // Never repair a missing head, a fork, or a rollback of the log.
        // The checkpoint is written last, so it is never ahead of the witness.
        let oldest = retained.as_ref().unwrap_or(&seen);
        let behind = *oldest != head.0;
        if (behind && *oldest != previous.0) || (seen != head.0 && seen != *oldest) {
            return Err(Error::Ledger);
        }
        if let Some(whole) = cut {
            file.0.set_len(whole)?;
        }
        if cut.is_some() || behind {
            file.0.sync_all()?;
        }
        if seen != head.0 {
            publish(&witness, head)?;
        }
        if let Some(path) = self.checkpoint.as_deref().filter(|_| behind) {
            publish(path, head)?;
        }
        *self.floor.lock().map_err(|_| Error::Ledger)? = head;
        Ok(Locked {
            floor: self.floor.clone(),
            read: self.read.clone(),
            checkpoint: self.checkpoint.clone(),
            file,
            witness,
            torn: false,
            state,
        })
    }

    /// Read and verify the whole log, which has to contain the event `floor`.
    /// Also tells where the log ends if an unfinished line follows it.
    fn load(&self, file: &File, floor: Sha256) -> Result<(State, Option<u64>)> {
        let mut input = BufReader::new(file);
        let mut line = String::new();
        input.read_line(&mut line)?;
        if line != header(self.id()) {
            return Err(Error::Ledger);
        }
        let mut state = State::new(digest(line.as_bytes()));
        let mut matched = state.head == floor;
        let mut whole = line.len() as u64;
        let mut cut = None;
        loop {
            line.clear();
            if input.read_line(&mut line)? == 0 {
                break;
            }
            let Some(text) = line.strip_suffix('\n') else {
                // A crash or a full disk cut this append short, so nobody acted on it.
                // Had it been confirmed, the heads would be ahead of the log.
                cut = Some(whole);
                break;
            };
            whole += line.len() as u64;
            let (hash, event) = text.split_once('\t').ok_or(Error::Ledger)?;
            state.apply(event)?;
            if hash != state.head.to_string() {
                return Err(Error::Ledger);
            }
            matched |= state.head == floor;
        }
        if !matched {
            return Err(Error::Ledger);
        }
        Ok((state, cut))
    }

    /// Bind once, before taking a snapshot. The lock serializes first enrollment
    /// with seat writers that could otherwise miss the switch to write-ahead mode.
    pub async fn enroll(&self, db: &mut Client) -> Result<()> {
        let tx = db.transaction().await?;
        tx.batch_execute("LOCK TABLE psyche_seat.recovery IN ACCESS EXCLUSIVE MODE")
            .await?;
        let _guard = self.lock()?;
        tx.execute(
            "INSERT INTO psyche_seat.recovery(ledger) VALUES ($1) ON CONFLICT DO NOTHING",
            &[&self.id()],
        )
        .await?;
        if tx
            .query_one("SELECT ledger FROM psyche_seat.recovery", &[])
            .await?
            .get::<_, Uuid>(0)
            != self.id()
        {
            return Err(Error::Ledger);
        }
        tx.commit().await?;
        Ok(())
    }

    /// For PostgresSeat::with_withdrawal_log. Only identities, never bodies.
    pub fn withdraw(&self, ledger: &str, seat: &str, source: &str) -> io::Result<()> {
        if ledger != self.id().to_string() {
            return Err(io::Error::other(Error::Ledger));
        }
        self.lock()
            .and_then(|mut log| {
                log.append(&format!(
                    "forget\t{}\t{}",
                    encode_string(seat.as_bytes()),
                    encode_string(source.as_bytes())
                ))
            })
            .map_err(io::Error::other)
    }

    /// Resolve an interrupted local policy change against the same verified
    /// history used by restore. None means the rules predate enrollment.
    pub fn exclusions_for(&self, seat: &str, owner: &str) -> Result<Option<String>> {
        Ok(self
            .lock()?
            .policies
            .get(&(seat.to_owned(), owner.to_owned()))
            .cloned())
    }

    /// Retain category choices outside old sets. Never supply the excluded values.
    pub fn exclude(&self, seat: &str, owner: &str, kinds: &str) -> Result<()> {
        self.lock()?.append(&format!(
            "exclude\t{}\t{}\t{}",
            encode_string(seat.as_bytes()),
            encode_string(owner.as_bytes()),
            encode_string(kinds.as_bytes())
        ))
    }

    pub fn pending_review(&self) -> Result<Option<Review>> {
        Ok(self.lock()?.review)
    }

    /// Only the core may call this, after the person has reviewed permissions and dates.
    pub fn confirm(&self, review: Review) -> Result<()> {
        self.lock()?.confirm(review)
    }

    /// The key identifies one external act across restores, retries and restarts.
    /// The ledger stays locked until `send` returns. An error of `send` leaves open
    /// whether the act happened: look for it and [record](Self::record) the answer
    /// before authorizing a new one.
    pub fn dispatch<T>(&self, key: &str, send: impl FnOnce() -> io::Result<T>) -> Result<T> {
        let mut log = self.lock()?;
        let number = log.start(key)?;
        let sent = send();
        let end = match &sent {
            Ok(_) => Stage::Delivered(String::new()),
            Err(_) => Stage::Uncertain,
        };
        // The act is over either way. Without this line it counts as uncertain.
        let _ = log.settle(digest(key.as_bytes()), number, end);
        Ok(sent?)
    }

    /// Where the delivery `key` stands: the attempt that arrived, or else the newest.
    pub fn standing(&self, key: &str) -> Result<Option<(u32, Stage)>> {
        let log = self.lock()?;
        let found = log.standing(digest(key.as_bytes()))?;
        Ok(found.map(|(number, stage)| (number, stage.clone())))
    }

    /// Every attempt of the delivery `key`, by its number.
    pub fn attempts(&self, key: &str) -> Result<BTreeMap<u32, Stage>> {
        let log = self.lock()?;
        let key = digest(key.as_bytes());
        log.standing(key)?;
        Ok(log.attempts.get(&key).cloned().unwrap_or_default())
    }

    /// Reserve an attempt before it goes out. [`Self::dispatch`] does the same
    /// around an act that blocks. This one does not hold the ledger during it.
    pub fn begin(&self, key: &str, number: u32) -> Result<()> {
        self.lock()?.begin(digest(key.as_bytes()), number)
    }

    /// Record how an attempt ended, or with [`Stage::Planned`] that somebody allows
    /// the next one. Proof of arrival stays, whatever comes after it.
    pub fn record(&self, key: &str, number: u32, stage: Stage) -> Result<()> {
        self.lock()?.settle(digest(key.as_bytes()), number, stage)
    }
}

#[cfg(all(test, unix))]
#[test]
fn inherited_descriptor_does_not_hold_the_ledger_after_release() {
    let dir = std::env::temp_dir().join(format!("psyche-ledger-{}", Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let ledger = Ledger::create(&dir).unwrap();
    let guard = ledger.lock().unwrap();
    // A concurrent fork shares the open file description until exec.
    let inherited = guard.file.0.try_clone().unwrap();
    assert!(matches!(ledger.lock(), Err(Error::Busy)));
    drop(guard);
    let reopened = ledger.checkpoint();
    drop(inherited);
    std::fs::remove_dir_all(dir).unwrap();
    reopened.unwrap();
}
