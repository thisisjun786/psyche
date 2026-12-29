// SPDX-License-Identifier: AGPL-3.0-only
//! Probe a model once, remember what really worked and mark what changed.
//!
//! [`Registry::register`] sends trials only for a model it has never seen.
//! Later calls compare the route, warn if it changed and send nothing. Only
//! [`Registry::reprobe`] sends trials again.
mod demand;
mod suite;

pub(crate) use demand::demands;
use psyche_outlets::{
    Cancel,
    capability::{
        Capability, Change, InvalidRoute, Lane, Record, RouteKey, Seen, Subject, Tried, Trouble,
        Verdict, digest, judge, public_name,
    },
};
use std::{
    fmt,
    fs::{File, TryLockError},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
pub use suite::standard;
pub(crate) use suite::trial;

/// A model that the host wants to use.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Registration {
    /// A public name that stays the same when the route changes. The lane, the
    /// route kind, the model and this name identify one registration.
    pub name: String,
    pub route: RouteKey,
    /// What the provider says about the model. It proves nothing. Only its
    /// digest is stored, to notice a change.
    pub metadata: Option<String>,
    /// What to try. [`standard`] has the usual options of a lane.
    pub options: Vec<Capability>,
}

/// The route differs from the one that was probed. Calls continue on the last
/// verdicts. Ask the person before calling [`Registry::reprobe`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Stale {
    pub name: String,
    pub lane: Lane,
    pub model: String,
    pub changes: Vec<Change>,
}

#[derive(Debug)]
pub enum RegistryError {
    Route(InvalidRoute),
    /// An option belongs to another lane than the route.
    Lane(Capability),
    /// The record would contain the connection's key.
    Secret,
    /// The stored record cannot be read. It is never replaced by a new probe
    /// without a request.
    Damaged,
    /// Nothing is registered under this name.
    Unregistered,
    Cancelled,
    Io(std::io::Error),
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Route(error) => error.fmt(f),
            Self::Lane(option) => write!(f, "The option \"{option}\" belongs to another lane"),
            Self::Secret => f.write_str("A registration must not contain the key"),
            Self::Damaged => f.write_str("The capability record is damaged. Probe the model again"),
            Self::Unregistered => f.write_str("The model is not registered"),
            Self::Cancelled => f.write_str("The probe was cancelled"),
            Self::Io(error) => write!(f, "The capability record is unavailable: {error}"),
        }
    }
}
impl std::error::Error for RegistryError {}

impl From<std::io::Error> for RegistryError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

type Warn = Arc<dyn Fn(&Stale) + Send + Sync>;

/// The records of this computer, one file each. They hold no key, account or
/// readable address.
#[derive(Clone)]
pub struct Registry {
    folder: PathBuf,
    warn: Warn,
}

impl Registration {
    fn seen(&self) -> Seen {
        Seen {
            route: self.route.clone(),
            metadata: self.metadata.as_deref().map(|text| digest(text.as_bytes())),
        }
    }

    pub(crate) fn check(&self, subject: &dyn Subject) -> Result<(), RegistryError> {
        self.route.check().map_err(RegistryError::Route)?;
        if !public_name(&self.name) {
            return Err(RegistryError::Route(InvalidRoute));
        }
        let foreign = |option: &&Capability| {
            option.lane() != self.route.lane || matches!(option, Capability::Unknown(_))
        };
        if let Some(option) = self.options.iter().find(foreign) {
            return Err(RegistryError::Lane(option.clone()));
        }
        let texts = [&self.name, &self.route.model_id, &self.route.api_protocol];
        let settings = self.options.iter().map(ToString::to_string);
        if texts.into_iter().any(|text| subject.reveals(text))
            || settings.into_iter().any(|text| subject.reveals(&text))
        {
            return Err(RegistryError::Secret);
        }
        Ok(())
    }

    /// Leave the version, address and protocol out: they can change.
    fn file(&self) -> String {
        let route = &self.route;
        let identity = (route.lane, route.route_kind, &route.model_id, &self.name);
        let identity = serde_json::to_vec(&identity).unwrap_or_default();
        format!("{}.json", digest(&identity))
    }
}

fn load(file: &Path) -> Result<Option<Record>, RegistryError> {
    match std::fs::read(file) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| RegistryError::Damaged),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn save(file: &Path, record: &Record) -> Result<(), RegistryError> {
    let folder = file
        .parent()
        .ok_or(ErrorKind::InvalidInput)
        .map_err(std::io::Error::from)?;
    let bytes = serde_json::to_vec_pretty(record).map_err(std::io::Error::from)?;
    let mut next = tempfile::NamedTempFile::new_in(folder)?;
    next.write_all(&bytes)?;
    next.as_file().sync_all()?;
    next.persist(file).map_err(|error| error.error)?;
    Ok(())
}

/// Hold other processes back while one changes the file.
fn hold(file: &Path) -> std::io::Result<File> {
    let lock = side(file, "lock")?;
    lock.lock()?;
    Ok(lock)
}

fn side(file: &Path, kind: &str) -> std::io::Result<File> {
    File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(file.with_extension(kind))
}

/// Show other processes that a probe runs, until this is dropped or the
/// process ends. Call it, and [`probing`], only while holding the file.
fn busy(file: &Path) -> std::io::Result<File> {
    let lock = side(file, "probe")?;
    lock.lock_shared()?;
    Ok(lock)
}

fn probing(file: &Path) -> std::io::Result<bool> {
    match side(file, "probe")?.try_lock() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

enum First {
    Known(Box<Record>),
    /// Nothing is known. The caller probes while it keeps this lock.
    Probe(File),
}

impl Registry {
    /// `warn` hears every time a stale record is used for a registration.
    /// This reads nothing and sends nothing.
    pub fn new(folder: PathBuf, warn: impl Fn(&Stale) + Send + Sync + 'static) -> Self {
        Self {
            folder,
            warn: Arc::new(warn),
        }
    }

    /// Every readable record, for a settings screen. This sends nothing.
    ///
    /// # Errors
    /// Fails if the folder or a record cannot be read.
    pub fn records(&self) -> Result<Vec<Record>, RegistryError> {
        let mut records = Vec::new();
        for file in self.files()? {
            records.extend(load(&file)?);
        }
        records.sort_by(|a, b| {
            let key = |r: &Record| {
                let route = &r.current.route;
                (route.lane, route.model_id.clone(), r.name.clone())
            };
            key(a).cmp(&key(b))
        });
        Ok(records)
    }

    fn files(&self) -> Result<Vec<PathBuf>, RegistryError> {
        let entries = match std::fs::read_dir(&self.folder) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(vec![]),
            entries => entries?,
        };
        let mut files = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_some_and(|kind| kind == "json") {
                files.push(path);
            }
        }
        Ok(files)
    }

    /// The record of one registration as it applies to the present route. This
    /// writes nothing, sends nothing and warns nobody.
    pub(crate) fn peek(
        &self,
        registration: &Registration,
    ) -> Result<Option<Record>, RegistryError> {
        let record = load(&self.folder.join(registration.file()))?;
        Ok(record.map(|record| Record {
            current: registration.seen(),
            ..record
        }))
    }

    /// The records of all other registrations, and how many are damaged.
    pub(crate) fn others(
        &self,
        known: &[&Registration],
    ) -> Result<(Vec<Record>, usize), RegistryError> {
        let known: Vec<_> = known.iter().map(|r| self.folder.join(r.file())).collect();
        let (mut records, mut damaged) = (Vec::new(), 0);
        for file in self.files()? {
            if known.contains(&file) {
                continue;
            }
            match load(&file) {
                Ok(record) => records.extend(record),
                Err(RegistryError::Damaged) => damaged += 1,
                Err(error) => return Err(error),
            }
        }
        Ok((records, damaged))
    }

    /// Bind a model. The first call for it sends one trial per option. Every
    /// later call sends nothing, also after a restart, a failed probe or a
    /// changed route. A changed route makes the record stale and warns.
    ///
    /// While another caller's probe has no verdict to offer yet, this waits
    /// for that probe.
    ///
    /// # Errors
    /// Fails if the registration is invalid, a record cannot be read or
    /// written, or the first probe or the wait for it is cancelled.
    pub async fn register(
        &self,
        registration: &Registration,
        subject: &dyn Subject,
        cancel: &Cancel,
    ) -> Result<Record, RegistryError> {
        registration.check(subject)?;
        let file = self.file(registration)?;
        let _busy = loop {
            match self.first(&file, registration)? {
                Some(First::Known(record)) => return Ok(*record),
                Some(First::Probe(busy)) => break busy,
                None => {}
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(RegistryError::Cancelled),
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        };
        self.run(&file, registration, 1, subject, cancel).await
    }

    /// What a registration finds. `None` asks it to wait and look again.
    fn first(
        &self,
        file: &Path,
        registration: &Registration,
    ) -> Result<Option<First>, RegistryError> {
        let _lock = hold(file)?;
        if let Some(mut record) = load(file)? {
            let blank = |tried: &Tried| tried.verdict == Verdict::Unverified;
            if record.options.iter().all(blank) && probing(file)? {
                return Ok(None);
            }
            let current = registration.seen();
            if record.current != current {
                record.current = current;
                save(file, &record)?;
            }
            self.tell(&record);
            return Ok(Some(First::Known(Box::new(record))));
        }
        let busy = busy(file)?;
        // Written before the first trial, so that a crash in between
        // cannot make the next start probe again.
        let seen = registration.seen();
        let record = Record {
            name: registration.name.clone(),
            probed: seen.clone(),
            current: seen,
            runs: 1,
            options: unverified(registration, &[]),
        };
        save(file, &record)?;
        Ok(Some(First::Probe(busy)))
    }

    /// Try every option again because the host or the person asked for it.
    /// Until it finishes, calls continue on the last verdicts.
    ///
    /// An option without a usable answer keeps its last verdict, and a changed
    /// client or description then stays stale. At another address or protocol
    /// it loses the verdict instead. If nothing answered, nothing changes.
    ///
    /// # Errors
    /// Fails if the model is not registered, a record cannot be written or the
    /// probe is cancelled.
    pub async fn reprobe(
        &self,
        registration: &Registration,
        subject: &dyn Subject,
        cancel: &Cancel,
    ) -> Result<Record, RegistryError> {
        registration.check(subject)?;
        let file = self.file(registration)?;
        let (run, _busy) = {
            let _lock = hold(&file)?;
            let busy = busy(&file)?;
            let seen = registration.seen();
            let mut record = match load(&file) {
                Ok(Some(record)) => record,
                Ok(None) => return Err(RegistryError::Unregistered),
                // An explicit request is the way out of a damaged record.
                Err(RegistryError::Damaged) => Record {
                    name: registration.name.clone(),
                    probed: seen.clone(),
                    current: seen.clone(),
                    runs: 0,
                    options: vec![],
                },
                Err(error) => return Err(error),
            };
            record.current = seen;
            record.runs += 1;
            record.options = unverified(registration, &record.options);
            save(&file, &record)?;
            (record.runs, busy)
        };
        self.run(&file, registration, run, subject, cancel).await
    }

    fn file(&self, registration: &Registration) -> Result<PathBuf, RegistryError> {
        std::fs::create_dir_all(&self.folder)?;
        Ok(self.folder.join(registration.file()))
    }

    fn tell(&self, record: &Record) {
        let changes = record.stale();
        if !changes.is_empty() {
            (self.warn)(&Stale {
                name: record.name.clone(),
                lane: record.current.route.lane,
                model: record.current.route.model_id.clone(),
                changes,
            });
        }
    }

    async fn run(
        &self,
        file: &Path,
        registration: &Registration,
        run: u64,
        subject: &dyn Subject,
        cancel: &Cancel,
    ) -> Result<Record, RegistryError> {
        let options = load(file)?.ok_or(RegistryError::Unregistered)?.options;
        let options = options.into_iter().map(|tried| tried.option);
        let (found, cancelled) = probe(&registration.route, options, subject, cancel).await;
        let _lock = hold(file)?;
        let mut record = load(file)?.ok_or(RegistryError::Unregistered)?;
        // A newer request has started. Its answers count, not these.
        if record.runs == run {
            let mut kept = false;
            // What another address proved says nothing about this one.
            let moved = !record.probed.route.same_place(&registration.route);
            let answered = |tried: &Tried| tried.verdict != Verdict::Unverified;
            let moved = moved && found.iter().any(answered);
            let mut measured = false;
            for new in found {
                let Some(old) = record.options.iter_mut().find(|o| o.option == new.option) else {
                    continue;
                };
                if new.verdict == Verdict::Unverified && !moved {
                    kept |= old.verdict != Verdict::Unverified;
                } else {
                    measured |= answered(&new);
                    old.verdict = new.verdict;
                }
            }
            if measured && !kept {
                record.probed = registration.seen();
            }
            save(file, &record)?;
        }
        if cancelled {
            return Err(RegistryError::Cancelled);
        }
        self.tell(&record);
        Ok(record)
    }
}

/// The lane's base first, then what was asked for, then what was known.
fn unverified(registration: &Registration, known: &[Tried]) -> Vec<Tried> {
    let base = registration.route.lane.base();
    let wanted = base.iter().chain(&registration.options);
    let mut options: Vec<Tried> = Vec::new();
    for option in wanted.chain(known.iter().map(|tried| &tried.option)) {
        if options.iter().any(|tried| tried.option == *option) {
            continue;
        }
        let before = known.iter().find(|tried| tried.option == *option);
        options.push(before.cloned().unwrap_or_else(|| Tried {
            option: option.clone(),
            verdict: Verdict::Unverified,
        }));
    }
    options
}

/// Send one trial per option, one after another. Without a working base the
/// other options are not worth a request and stay unverified.
async fn probe(
    route: &RouteKey,
    options: impl Iterator<Item = Capability>,
    subject: &dyn Subject,
    cancel: &Cancel,
) -> (Vec<Tried>, bool) {
    let mut found = Vec::new();
    let mut halted = false;
    let mut cancelled = false;
    for option in options {
        let trial = if halted {
            None
        } else {
            suite::trial(&option, &route.model_id)
        };
        let verdict = match trial {
            None => Verdict::Unverified,
            Some(trial) => match subject.ask(&trial, cancel).await {
                Ok(output) => judge(&option, &trial, &output),
                Err(Trouble::Refused) => {
                    Verdict::Failed(psyche_outlets::capability::Failure::Rejected)
                }
                Err(Trouble::Inconclusive) => Verdict::Unverified,
                Err(Trouble::Cancelled) => {
                    cancelled = true;
                    Verdict::Unverified
                }
            },
        };
        halted |= cancelled
            || (route.lane.base().as_ref() == Some(&option) && verdict != Verdict::Verified);
        found.push(Tried { option, verdict });
    }
    (found, cancelled)
}
