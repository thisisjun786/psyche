// SPDX-License-Identifier: AGPL-3.0-only
//! Assemble the installed command around one exclusive session writer.
use crate::cli::{Exit, Options, WorkMode};
use crate::hands::Reach;
use crate::models::RecallModels;
use crate::pieria::{Approvals, Product};
use crate::program::{Backend, Failure, Folder, Start};
use crate::{bridge::Bridge, config, hands, index, input, listing, session, subscription};
pub(crate) mod books;
mod current;
mod depth;
#[cfg(any(test, feature = "evaluation-clock"))]
mod evaluation;
pub(crate) mod judgments;
pub(crate) mod noted;
mod open;
pub(crate) mod placing;
mod routes;
mod spare;
pub(crate) mod switch;
pub(crate) mod tiers;
pub(crate) mod titles;
use crate::calls::{Calls, Endpoint};
use psys_cognition::mind::{
    engine::{
        Engine as Mind,
        peer::{Dreamer, Experience},
    },
    ports::View,
    recall::MemoryView,
};
pub use psys_kit::judgments::JudgmentObserver;
use psys_kit::{assembly, look_back::delete};
use psys_model::{Clock, Gateway};
use psys_outlets::commit::Commit;
use psys_outlets::store::{Opened, StoreError, Writer};
use psys_outlets::{BoxFuture, Store};
use psys_runtime::{How, Icarus, Module, Parts, host::dispatch::Dispatcher};
use psys_session_journal::{FileStore, Session, SessionStore, Sessions};
use psys_types::{
    At, CallKind, ChildGrant, Delivery, Entry, Item, Json, Lane, Limits, Note, Opening, RunId,
    SessionKey, SourceRef,
};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::{Arc, OnceLock, mpsc::SyncSender};
use std::time::{SystemTime, UNIX_EPOCH};

// Policy comes from the trusted launcher, never model output or the work folder.
// Bind exact, original journal revisions. A missing or retired witness grants nothing.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PeerPolicy {
    owner: [String; 3],
    sessions: std::collections::BTreeMap<String, bool>,
    experiences: Vec<Witness>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Witness {
    session: String,
    seq: u64,
    revision: u64,
    id: u64,
    start: usize,
    end: usize,
    #[serde(rename = "target")]
    _target: Target,
    world_record: Option<u64>,
}

/// Memory concludes something only about the person.
#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Target {
    Person,
}

/// What a provider knows a conversation of this folder by.
pub(crate) fn affinity(dir: &Path, name: &str) -> std::io::Result<String> {
    let hash = Sha256::new()
        .chain_update(dir.canonicalize()?.as_os_str().as_encoded_bytes())
        .chain_update([0])
        .chain_update(name.as_bytes())
        .finalize();
    Ok(base16ct::lower::encode_string(&hash))
}

impl PeerPolicy {
    async fn bind(
        self,
        db: &Sessions,
        key: &SessionKey,
        seat: &dyn Commit,
    ) -> Result<Dreamer, Failure> {
        let owner = &key.owner;
        let invalid = || Failure::new(Exit::Config, "invalid peer observation policy");
        if self.owner != [owner.product(), owner.person(), owner.agent()] {
            return Err(invalid());
        }
        let mut policy = Dreamer::new(owner.clone(), Wall.now());
        let allowed = self.sessions.into_iter().filter(|(_, allowed)| *allowed);
        policy.sessions = allowed.map(|(session, _)| session).collect();
        for witness in self.experiences {
            if !policy.sessions.contains(&witness.session) {
                continue;
            }
            let origin = index::session(owner, &witness.session);
            let Ok(history) = db.entries(&origin) else {
                continue;
            };
            if index::parent(&history.items).is_some()
                || history.withdrawn.contains(&witness.seq)
                || history.origins.iter().any(|(end, _)| witness.seq <= *end)
            {
                continue;
            }
            let Some(item) = history
                .items
                .iter()
                .find(|i| i.seq == witness.seq && i.revision == witness.revision)
            else {
                continue;
            };
            let Entry::Words(words) = &item.event else {
                continue;
            };
            let reason = witness.start..witness.end;
            if words
                .text
                .get(reason.clone())
                .is_none_or(|s| s.trim().is_empty())
            {
                return Err(invalid());
            }
            let source = psys_kit::evidence::source(&origin, item, &[]);
            if let Some(seq) = witness.world_record {
                use psys_world::life::ledger::{Body, VERSION};
                let world = crate::clotho::owner(owner);
                let rows = seat
                    .read("world", &world, seq.saturating_sub(1), 1)
                    .await
                    .map_err(|_| invalid())?;
                let Some(row) = rows
                    .first()
                    .filter(|r| r.seq == seq && r.proposal.kind == "life_close")
                else {
                    continue;
                };
                let value: serde_json::Value =
                    serde_json::from_str(&row.proposal.body.0).map_err(|_| invalid())?;
                if value["v"] != VERSION {
                    continue;
                }
                let Body::Close(close) = serde_json::from_value(value).map_err(|_| invalid())?
                else {
                    continue;
                };
                if !close.sides.iter().any(|side| side.agent == owner.agent()) {
                    continue;
                }
                let Some(what) = close.what else { continue };
                // World is always fiction, and nothing may read it as real life.
                let at = (seq, row.proposal.at);
                policy.witnessed((&source).into(), at, true, what);
            }
            let event = Experience {
                id: witness.id,
                reason,
            };
            if policy.experiences.insert((&source).into(), event).is_some() {
                return Err(invalid());
            }
        }
        Ok(policy)
    }
}

/// Register Atropos so that its notes leave out the rules that the person
/// withdrew, also in another process a moment ago.
fn recalls<M, H>(
    plugs: &mut psys_outlets::outlets::Plugs,
    rules: Option<&Arc<psys_behavior::habits::Habits>>,
    memory: &M,
    heard: H,
) where
    M: psys_outlets::outlets::Plug<psys_outlets::outlets::Opening>
        + psys_outlets::outlets::Plug<psys_outlets::outlets::Shortening>
        + Clone
        + 'static,
    H: psys_outlets::outlets::Plug<psys_outlets::outlets::Heard> + 'static,
{
    fn fresh<P>(
        rules: &Arc<psys_behavior::habits::Habits>,
        plug: P,
    ) -> psys_behavior::habits::Fresh<P> {
        psys_behavior::habits::Fresh {
            rules: rules.clone(),
            plug,
        }
    }
    let Some(rules) = rules else {
        plugs.opening.push(Box::new(memory.clone()));
        plugs.shortening.push(Box::new(memory.clone()));
        plugs.heard.push(Box::new(heard));
        return;
    };
    plugs.opening.push(Box::new(fresh(rules, memory.clone())));
    plugs
        .shortening
        .push(Box::new(fresh(rules, memory.clone())));
    plugs.heard.push(Box::new(fresh(rules, heard)));
}

/// Core and the evaluation use the same Moirai configuration. Storing a
/// conversation asks the model only to extract statements. Repeated ones are
/// linked by code. A recall that shows two possible states of one thing has
/// that pair compared once, by the background worker. What is built on the
/// statements waits for a rest, see [`crate::hygiene::Tended`].
pub fn memory_engine(
    seat: Arc<dyn Commit>,
    past: Arc<dyn psys_outlets::past::Past>,
    view: Arc<dyn psys_cognition::mind::ports::View>,
    model: String,
) -> Mind {
    Mind::new(seat, past, view, model)
        .with_short_facts()
        .with_thought(Arc::new(psys_cognition::mind::period::Duplicate))
}

pub(crate) fn switch_or(name: &str, default: bool) -> Result<bool, Failure> {
    Ok(switch_set(name)?.unwrap_or(default))
}

fn switch_set(name: &str) -> Result<Option<bool>, Failure> {
    match std::env::var_os(name)
        .as_deref()
        .map(std::ffi::OsStr::to_str)
    {
        None => Ok(None),
        Some(Some("off")) => Ok(Some(false)),
        Some(Some("on")) => Ok(Some(true)),
        _ => Err(Failure::new(
            Exit::Config,
            format!("{name} must be on or off"),
        )),
    }
}

#[derive(Default)]
pub struct App {
    #[cfg(any(test, feature = "evaluation-clock"))]
    evaluation_time: Option<At>,
    signals: bool,
    bridge_scope: Option<crate::t3::Scope>,
    judgments: Option<Arc<dyn JudgmentObserver>>,
    models: Option<RecallModels>,
    product: OnceLock<Result<Product, Failure>>,
}

impl App {
    /// Only the executable owns process-wide signal handling.
    #[must_use]
    pub fn command() -> Self {
        Self {
            signals: true,
            ..Self::default()
        }
    }

    /// The request format an earlier conversation last used, if it can be read.
    #[must_use]
    pub fn format_of(&self, dir: &Path, session: &str) -> Option<&'static str> {
        crate::recovery_sessions::ready(dir).ok()?;
        let key = index::session(&self.product().ok()?.owner, session);
        let entries = crate::journals::of(dir).ok()?.current(&key).ok()?;
        Some(recorded(&entries.items)?.format.name())
    }

    fn dispatcher(
        &self,
        plugs: psys_outlets::outlets::Plugs,
    ) -> Result<Dispatcher, psys_runtime::host::dispatch::AssemblyError> {
        #[cfg(any(test, feature = "evaluation-clock"))]
        if let Some(at) = self.evaluation_time {
            return Dispatcher::with_clock(plugs, Arc::new(evaluation::Timeline::new(at)));
        }
        Dispatcher::new(plugs)
    }

    pub(crate) fn for_bridge(scope: crate::t3::Scope) -> Self {
        Self {
            bridge_scope: Some(scope),
            ..Self::command()
        }
    }

    /// Observe measurements from the dedicated route.
    pub fn with_judgment_observer(mut self, observer: Arc<dyn JudgmentObserver>) -> Self {
        self.judgments = Some(observer);
        self
    }

    /// Recall with these models in place of the local ones from the settings.
    pub fn with_recall_models(mut self, models: RecallModels) -> Self {
        self.models = Some(models);
        self
    }

    /// Bind host-authorized work to the same product, owner and storage as chat.
    /// No model call or tool grant is involved.
    pub async fn work_records(
        &self,
        sessions: &Path,
    ) -> Result<crate::completion::Records, Failure> {
        let owner = self.product()?.owner.clone();
        let setting = std::env::var_os(crate::database::SETTING);
        let seat = crate::seat::select(sessions, setting.as_deref(), &mut Vec::new()).await?;
        Ok(crate::completion::Records::new(seat, owner))
    }

    /// Check that a new conversation can open in `folder` before a full-screen
    /// client takes over the terminal. Nothing is written.
    ///
    /// # Errors
    /// Names a setting or an installation that would stop the session.
    pub fn ready(&self, folder: &Path) -> Result<(), Failure> {
        let product = self.product()?;
        let wrong = |cause: &str| Failure::new(Exit::Config, cause);
        let dir = config::home().map_err(wrong)?.join("sessions");
        hands::check(folder, &dir)?;
        let model = config::model_with_default(None, product.agent.model.as_deref());
        model.map_err(wrong)?;
        crate::external::servers(&product.mcp_servers)?;
        Ok(())
    }

    fn product(&self) -> Result<&Product, Failure> {
        self.product
            .get_or_init(crate::contexts::product)
            .as_ref()
            .map_err(|e| Failure::new(e.0, &e.1))
    }
}

/// How long opening a session may embed history. The background worker does
/// the rest, unless the caller waits for the engines anyway.
const VECTORS_WITHIN: std::time::Duration = std::time::Duration::from_secs(10);

pub(crate) struct Wall;
impl Clock for Wall {
    fn now(&self) -> At {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        #[cfg(debug_assertions)]
        let now = now.saturating_add(skipped());
        At(now)
    }
}

impl Wall {
    /// Sleep on this clock.
    pub async fn sleep(&self, ms: u64) {
        #[cfg(debug_assertions)]
        if SKIP.is_some() {
            let end = self.now().0.saturating_add(ms);
            while self.now().0 < end {
                tokio::time::sleep(std::time::Duration::from_millis(50.min(ms))).await;
            }
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    }
}

/// A file with the milliseconds that a test has let pass at once. It can write another
/// number while the program runs. A release build has no such setting.
#[cfg(debug_assertions)]
static SKIP: std::sync::LazyLock<Option<std::ffi::OsString>> =
    std::sync::LazyLock::new(|| std::env::var_os("PSYCHE_TEST_SKIP"));

#[cfg(debug_assertions)]
fn skipped() -> u64 {
    let text = SKIP
        .as_ref()
        .and_then(|file| std::fs::read_to_string(file).ok());
    text.and_then(|text| text.trim().parse().ok()).unwrap_or(0)
}

// Reading the opening and passing the same descriptor to Icarus keeps the
// exclusive lock across selection, validation and revival.
#[derive(Clone)]
struct Locked {
    file: Arc<SessionStore>,
    files: psys_kit::forget::Files,
    // Stored on the opening envelope. Markdown within either part is arbitrary.
    addition_bytes: Option<usize>,
    /// The route of the model, stored on the envelope of each choice.
    via: switch::Via,
    /// Set for a child session, which stays on the route it began on.
    child: Option<Arc<switch::Switch>>,
}

impl Locked {
    fn new(file: SessionStore, files: psys_kit::forget::Files) -> Self {
        Self {
            file: Arc::new(file),
            files,
            via: Default::default(),
            child: None,
            addition_bytes: None,
        }
    }
}

fn recorded_addition_bytes(lines: &[Json]) -> Result<Option<usize>, Failure> {
    let Some(first) = lines.first() else {
        return Ok(None);
    };
    #[derive(serde::Deserialize)]
    struct Envelope {
        addition_bytes: Option<usize>,
    }
    serde_json::from_str::<Envelope>(&first.0)
        .map(|line| line.addition_bytes)
        .map_err(|_| storage(StoreError::Damaged { seq: 1 }))
}

#[cfg(test)]
pub(crate) mod talks;

/// A journal as every conversation of this product writes it.
#[cfg(test)]
pub(crate) fn locked(file: SessionStore) -> impl Store {
    Locked::new(file, Default::default())
}

pub mod advise;
pub mod space;
mod steps;
pub mod world;

struct JournalTalks {
    db: Sessions,
    key: SessionKey,
    writer: std::sync::Weak<SessionStore>,
}

impl crate::clotho::Talks for JournalTalks {
    fn told(&self) -> Result<Vec<Note>, String> {
        self.db
            .delivered_notes(
                &self.key.owner,
                &[crate::clotho::TODAY, crate::clotho::HEARD],
            )
            .map_err(|e| format!("cannot read delivered notes: {e:?}"))
    }

    fn shown(&self) -> Result<bool, String> {
        let entries = self
            .db
            .entries(&self.key)
            .map_err(|e| format!("cannot read this conversation: {e:?}"))?;
        let last = entries
            .items
            .iter()
            .rev()
            .find_map(|item| match &item.event {
                Entry::Shortened(last) => Some(last),
                _ => None,
            });
        // Earlier versions brought the day along with the summary.
        if last.is_some_and(|last| last.notes.iter().any(crate::note::ours)) {
            return Ok(true);
        }
        let cut = last.map_or(0, |last| last.cut);
        let names = [crate::clotho::TODAY, crate::clotho::HEARD];
        Ok(entries.items.iter().any(|item| {
            item.seq > cut
                && matches!(&item.event, Entry::Note(name, _) if names.contains(&name.as_str()))
        }))
    }

    fn ended(&self) -> Result<Vec<(SourceRef, At)>, String> {
        let ended = self
            .db
            .world_exchanges(&self.key.owner)
            .map_err(|e| format!("cannot read exchanges: {e:?}"))?;
        Ok(ended
            .into_iter()
            .map(|(run, at)| {
                // Past's run/ revision moves when evidence arrives or is withdrawn.
                let id = format!("talk/{run}");
                (SourceRef { id, revision: 1 }, at)
            })
            .collect())
    }

    fn talking(&self) -> Result<bool, String> {
        // Only this driver's writer counts. A crash can leave unfinished
        // words on disk, and the background worker can outlive the driver.
        let Some(_writer) = self.writer.upgrade() else {
            return Ok(false);
        };
        self.db
            .unfinished_world_exchange(&self.key)
            .map_err(|e| format!("cannot check active exchange: {e:?}"))
    }
}

#[derive(Default)]
struct Village {
    worker: Option<(psys_types::Owner, crate::clotho::Engine)>,
    talk: Option<crate::clotho::Talk>,
}

/// Everyone the product declares, for a command that opens spaces without a conversation.
fn cast(
    product: &Product,
    dir: &Path,
    seat: Arc<dyn psys_kit::seat::CoreSeat>,
    policy: Option<Arc<dyn psys_kit::exclusions::RuleLog>>,
    views: crate::views::Views,
) -> Result<crate::pieria::people::Cast, Failure> {
    let engines = product.engines(None)?;
    let exclusions = psys_kit::exclusions::Exclusions::open_with_log(dir, &product.owner, policy)
        .map_err(|cause| Failure::new(Exit::Session, cause))?;
    let lachesis = engines.iter().any(|name| name == "pieria");
    crate::pieria::people::Cast::new(product, lachesis, seat, exclusions, views)
}

fn load_village(
    talks: JournalTalks,
    seat: Arc<dyn Commit>,
    profile: psys_types::CallProfile,
    shift: crate::clotho::Shift,
    cast: crate::pieria::people::Cast,
) -> Result<Village, Failure> {
    use crate::clotho::{Engine, Talk, worker};
    use psys_outlets::outlets::{Opening, Outlet};
    // Dispatch bounds the note calls, but reading the configuration happens
    // before dispatch. A stalled read must not hold up startup or shutdown.
    let load = move || {
        let home = config::home()?;
        let owner = talks.key.owner.clone();
        let talks = Arc::new(talks);
        let engine = worker(
            &home,
            &owner,
            seat.clone(),
            &profile,
            Some(talks.clone()),
            shift,
            &cast,
        )?;
        let talk = if matches!(engine, Some((_, Engine::Living(_)))) {
            Talk::new(&home, &owner, seat, &profile, talks, &cast)?.map(|talk| talk.shifted(shift))
        } else {
            None
        };
        Ok::<_, String>(Village {
            worker: engine,
            talk,
        })
    };
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    let start = std::thread::Builder::new().spawn(move || {
        let _ = send.send(load());
    });
    let result = start.map_err(|cause| cause.to_string()).and_then(|_| {
        receive
            .recv_timeout(std::time::Duration::from_millis(Opening::LIMIT_MS))
            .map_err(|_| "it did not start in time")?
    });
    result.map_err(|why| Failure(Exit::Session, format!("Clotho cannot start: {why}")))
}

impl Store for Locked {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        Box::pin(async move {
            let opened = self.file.open(key.clone()).await?;
            if let Some(switch) = &self.child {
                let recorded = switch::Via::recorded(&opened.lines);
                self.via.set(switch.bind(&key, recorded));
            }
            Ok(opened)
        })
    }
    fn append<'a>(
        &'a self,
        writer: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let mut tagged = None;
            for (i, raw) in lines.iter().enumerate() {
                let marks = [r#""words""#, r#""opened""#, r#""model_changed""#];
                if !marks.iter().any(|mark| raw.0.contains(mark)) {
                    continue;
                }
                let seq = after + i as u64 + 1;
                let mut envelope: serde_json::Value =
                    serde_json::from_str(&raw.0).map_err(|_| StoreError::Damaged { seq })?;
                match envelope["item"]["kind"].as_str() {
                    Some("words") => self.files.attach(seq, &mut envelope),
                    Some("opened") => {
                        self.via.attach(&mut envelope);
                        // The folder can be a worktree that is removed later.
                        let folder = envelope["item"]["data"]["grant"]["folder"].as_str();
                        let folder = folder.filter(|folder| !folder.trim().is_empty());
                        if let Some(id) = folder.and_then(psys_kit::project::of_repository) {
                            envelope["project"] = id.into();
                        }
                    }
                    Some("model_changed") => self.via.attach(&mut envelope),
                    _ => continue,
                }
                tagged.get_or_insert_with(|| lines.to_vec())[i] = Json(envelope.to_string());
            }
            if after == 0
                && let Some(bytes) = self.addition_bytes
            {
                let batch = tagged.get_or_insert_with(|| lines.to_vec());
                let first = batch.first_mut().ok_or(StoreError::Damaged { seq: 1 })?;
                let mut line: serde_json::Value =
                    serde_json::from_str(&first.0).map_err(|_| StoreError::Damaged { seq: 1 })?;
                line["addition_bytes"] = serde_json::json!(bytes);
                first.0 = line.to_string();
            }
            self.file
                .append(writer, after, tagged.as_deref().unwrap_or(lines))
                .await
        })
    }
}

fn storage(error: StoreError) -> Failure {
    Failure::new(
        Exit::Session,
        match error {
            StoreError::Taken => "session is already open",
            StoreError::Damaged { .. } => "damaged session",
            StoreError::Newer { .. } => "session requires a newer version",
            StoreError::Unsure(_) => {
                FileStore::path_message(&error).unwrap_or("session storage unavailable")
            }
        },
    )
}

fn runtime_failure(mut error: psys_runtime::Error, hidden: &[String]) -> Failure {
    // Keep credentials out of the diagnostic even for a direct worker failure.
    if let psys_runtime::Error::Failure(text) = &mut error {
        for value in hidden {
            *text = text.replace(value, "[redacted]");
        }
    }
    match error {
        psys_runtime::Error::Store(e) => storage(e),
        cause => Failure(Exit::Session, cause.to_string()),
    }
}

const ACCESS_FULL: &str = "access-full";
const ACCESS_WORKSPACE: &str = "access-workspace";
const ACCESS_CONFINED: &str = "access-confined";

fn access_note(reach: Reach) -> (&'static str, &'static str) {
    match reach {
        Reach::Full => (
            ACCESS_FULL,
            "Tool access changed. Shell commands now run without the sandbox, with every installed program and the network. File tools accept any path.",
        ),
        Reach::Workspace => (
            ACCESS_WORKSPACE,
            "Tool access changed. Shell commands now run in an ordinary shell with every installed program. File tools accept any path. Commands and edits run at once. The person is asked only before a command that would wipe the whole computer or a whole home folder.",
        ),
        Reach::Confined => (
            ACCESS_CONFINED,
            "Tool access changed. Shell commands now run in a sandbox with basic file and text utilities only. File tools stay in the session directory.",
        ),
    }
}

/// Compare with what the model last read, from a later note or the opening.
fn access_changed(items: &[Item], reach: Reach) -> bool {
    let noted = items.iter().rev().find_map(|item| match &item.event {
        Entry::Note(name, _) if name == ACCESS_FULL => Some(Reach::Full),
        Entry::Note(name, _) if name == ACCESS_WORKSPACE => Some(Reach::Workspace),
        Entry::Note(name, _) if name == ACCESS_CONFINED => Some(Reach::Confined),
        _ => None,
    });
    let Some(Entry::Opened(opening)) = items.first().map(|item| &item.event) else {
        return false;
    };
    // Only some definitions depend on access, and a product can omit them.
    let confined = Reach::Confined.tools();
    let changing: Vec<_> = Reach::Full
        .tools()
        .into_iter()
        .filter(|tool| !confined.contains(tool))
        .map(|tool| tool.name)
        .collect();
    let saved = opening.tools.iter().filter(|t| changing.contains(&t.name));
    let saved: Vec<_> = saved.collect();
    if saved.is_empty() {
        return false;
    }
    let read = |reach: Reach| {
        let tools = reach.tools();
        saved.iter().all(|tool| tools.contains(tool))
    };
    // Earlier versions always confined these tools and said it differently.
    let opened = || match reach {
        Reach::Confined => !read(Reach::Full) && !read(Reach::Workspace),
        other => read(other),
    };
    !noted.map_or_else(opened, |noted| noted == reach)
}

/// The opening with every later change of the model applied.
pub(crate) fn recorded(items: &[Item]) -> Option<Opening> {
    let Entry::Opened(saved) = &items.first()?.event else {
        return None;
    };
    let mut saved = (**saved).clone();
    for item in items {
        if let Entry::ModelChanged {
            model,
            format,
            effort,
            thinking,
            ..
        } = &item.event
        {
            saved.model.clone_from(model);
            saved.format = *format;
            saved.effort.clone_from(effort);
            saved.thinking.clone_from(thinking);
        }
    }
    Some(saved)
}

fn settings(
    (product, calls): (&Product, &Calls),
    key: &SessionKey,
    options: &Options,
    folder: &Folder,
    items: &[Item],
    addition_bytes: Option<usize>,
    mut tools: Vec<psys_types::Tool>,
) -> Result<Opening, Failure> {
    if !items.is_empty() {
        let saved = recorded(items)
            .ok_or_else(|| Failure::new(Exit::Session, "missing session opening"))?;
        let ended = items.last().is_some_and(|last| {
            items
                .iter()
                .rev()
                .any(|i| i.run == last.run && matches!(i.event, Entry::Ended { .. }))
        });
        let code = if ended { Exit::Session } else { Exit::Usage };
        if options.model.as_ref().is_some_and(|v| v != &saved.model) {
            return Err(Failure::new(
                code,
                "model differs from the recorded session",
            ));
        }
        if options.effort.as_ref().is_some_and(|v| v != &saved.effort) {
            return Err(Failure::new(
                code,
                "effort differs from the recorded session",
            ));
        }
        if options.max_output.is_some_and(|v| v != saved.max_output) {
            return Err(Failure::new(
                code,
                "output limit differs from the recorded session",
            ));
        }
        let matches = |fixed: &str| {
            if let Some(bytes) = addition_bytes {
                return options.instructions.is_none()
                    && fixed.len() == bytes
                    && saved.fixed.ends_with(fixed);
            }
            fixed == saved.fixed
        };
        if (options.instructions.is_some() || !options.append_instructions.is_empty())
            && !matches(&folder.instructions.fixed)
        {
            return Err(Failure::new(
                Exit::Session,
                "instructions differ from the recorded session",
            ));
        }
        return Ok(saved);
    }
    let model =
        config::model_with_default(options.model.as_deref(), product.agent.model.as_deref())
            .map_err(|e| Failure::new(Exit::Config, e))?;
    let (effort, thinking) = match (&options.effort, calls.chat_thinking()) {
        (Some(effort), _) => (effort.clone(), None),
        (None, Some(chosen)) => chosen,
        (None, None) => {
            let own = product.agent.effort.clone();
            let usual = || subscription::chat_effort(calls.chat_provider(), &model.model).into();
            (own.unwrap_or_else(usual), None)
        }
    };
    if let Some(names) = &product.agent.tools {
        tools.retain(|tool| names.contains(&tool.name));
    }
    Ok(Opening {
        affinity: key.clone(),
        format: model.format,
        model: model.model,
        effort,
        thinking,
        max_output: options
            .max_output
            .unwrap_or_else(|| calls.chat_max_output()),
        lane: Lane("chat".into()),
        fixed: String::new(),
        tail: String::new(),
        grant: ChildGrant {
            tools: tools.iter().map(|t| t.name.clone()).collect(),
            folder: folder.path.clone(),
            limits: Limits::OPEN,
        },
        tools,
        shape: None,
        parent: None,
    })
}

/// Refuses a grant for a tool that no session can have. A mistyped name would
/// otherwise cost a whole answer before the act is refused.
fn known_tools(
    allow: &[String],
    opening: &Opening,
    external: &psys_kit::external::External,
) -> Result<(), Failure> {
    let offered: Vec<_> = opening
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    // A tool that is switched off here is no mistake. A script can name it always.
    let mut known: Vec<_> = Reach::Full.tools().into_iter().map(|t| t.name).collect();
    known.extend(crate::memory::tools().into_iter().map(|tool| tool.name));
    known.extend(
        [
            psys_kit::status::STATUS,
            psys_kit::forge::TOOL,
            psys_kit::originals::TOOL,
            psys_kit::browser::TOOL,
            psys_kit::desktop::TOOL,
            psys_kit::scenario::TOOL,
            psys_kit::space::TOOL,
            psys_kit::tool_help::HELP,
            psys_kit::persona::PERSONA,
            psys_kit::contexts::OPEN,
            psys_runtime::CODE_TOOL,
        ]
        .map(String::from),
    );
    let strange = |name: &&String| {
        *name != "all"
            && !offered.contains(&name.as_str())
            && !known.contains(name)
            && !external.serves(name)
    };
    let Some(name) = allow.iter().find(strange) else {
        return Ok(());
    };
    Err(Failure::new(
        Exit::Usage,
        format!(
            "unknown tool in --allow: {}. Nothing was sent. This session has: {}",
            name.escape_debug(),
            offered.join(", ")
        ),
    ))
}

impl Backend for App {
    type Live = Bridge;
    fn list(&self, dir: &Path) -> Result<Vec<listing::Row>, Failure> {
        index::list(&self.product()?.owner, dir)
    }
    fn receipts(&self, dir: &Path, session: &str) -> Result<Vec<listing::CacheReceipt>, Failure> {
        index::receipts(&self.product()?.owner, dir, session)
    }
    fn child_receipts(
        &self,
        dir: &Path,
        selected: Option<&str>,
    ) -> Result<Vec<listing::ChildUsage>, Failure> {
        index::children(&self.product()?.owner, dir, selected)
    }
    fn engine_receipts(
        &self,
        dir: &Path,
    ) -> Result<psys_runtime::drive::receipts::Report, Failure> {
        crate::recovery_sessions::ready(dir)?;
        let files = psys_runtime::drive::receipts::FileReceipts::at(dir);
        let owner = &self.product()?.owner;
        let mut report = files.read(owner)?;
        let rooms = [Some(crate::clotho::owner(owner)), advise::owner(owner)];
        for room in rooms.into_iter().flatten().filter(|room| room != owner) {
            let more = files.read(&room)?;
            report.attempts.extend(more.attempts);
            report.damaged += more.damaged;
        }
        Ok(report)
    }
    fn lane_receipts(
        &self,
        dir: &Path,
    ) -> Result<psys_runtime::drive::receipts::LaneReport, Failure> {
        let files = psys_runtime::drive::receipts::FileLanes::at(dir);
        Ok(files.read(&self.product()?.owner)?)
    }
    fn saving_receipts(
        &self,
        dir: &Path,
    ) -> Result<psys_runtime::drive::receipts::SavingReport, Failure> {
        let files = psys_runtime::drive::receipts::FileSavings::at(dir);
        Ok(files.read(&self.product()?.owner)?)
    }
    fn fork(&self, dir: &Path, from: &str, to: &str) -> Result<(), Failure> {
        index::fork(&self.product()?.owner, dir, from, to)
    }
    fn forget(
        &self,
        dir: &Path,
        name: Option<&str>,
        text: &str,
    ) -> Result<Option<crate::protocol::Event>, Failure> {
        use crate::protocol::Event;
        use psys_kit::forget::{Requests, Resolution, Target, parse};
        let target = parse(text);
        // A file that the person never gave is no message to remove.
        let ask = || {
            (!matches!(target, Some(Target::File(_)))).then(|| Event::ForgetQuestion {
                id: 1,
                matches: vec![],
                proposed: None,
            })
        };
        let Some(name) = name else { return Ok(ask()) };
        let key = index::session(&self.product()?.owner, name);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let setting = std::env::var_os(crate::database::SETTING);
        let selected = rt
            .block_on(crate::seat::select_for_chat(
                dir,
                setting.as_deref(),
                &mut Vec::new(),
            ))
            .map_err(|Failure(code, cause)| {
                Failure(
                    code,
                    crate::forget::unreachable(cause, dir, Some(&key), true),
                )
            })?;
        let crate::seat::Selected {
            seat, index, db, ..
        } = selected;
        let requested = psys_kit::forget::Requested::at(dir, &key);
        let connected = crate::seat::connected(dir);
        let store = match db.resume(&key) {
            Ok(store) => store,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ask()),
            Err(_) => {
                return Err(Failure::new(
                    Exit::Session,
                    "Cannot open this session for withdrawal.",
                ));
            }
        };
        let gate = hands::gate();
        let mut session = rt
            .block_on(Session::open(key.clone(), RunId(1), &gate, store))
            .map_err(storage)?;
        let items = session.items().map_err(storage)?;
        if index::parent(items).is_some() {
            return Err(Failure::new(Exit::Session, "resume the parent session"));
        }
        if let Some(last) = items.last() {
            session.enter_run(&key, last.run, &gate).map_err(storage)?;
        }
        let withdraw = |session: &mut Session<SessionStore>, seq| {
            let before = db.entries(&key);
            let result = requested
                .begin(seq)
                .map_err(|e| psys_runtime::Error::Failure(e.to_string()))
                .and_then(|()| {
                    rt.block_on(psys_runtime::forget_message(session, seat.as_ref(), seq))
                })
                .and_then(|()| match &index {
                    Some(index) => rt.block_on(index.erase(&key.owner, seat.clone(), db.clone())),
                    None => Ok(()),
                });
            if let (Ok(()), Ok(before)) = (&result, &before) {
                titles::drop_for(&db, &key, seq, before);
            }
            if result.is_ok() && requested.verified(seq).is_err() {
                eprintln!("psyche: The removal is complete, but its progress note remains.");
            }
            crate::forget::receipt(1, seq, result, connected)
        };
        let items = session.items().map_err(storage)?;
        // An interrupted sweep has already hidden the line from normal
        // selection. Only the exact number and its own durable marker can
        // authorize retrying that same withdrawal.
        if let Some(Target::Sequence(seq)) = target
            && let Some(item) = items
                .iter()
                .find(|i| i.seq == seq && matches!(i.event, Entry::Words(_)))
        {
            let source = session.line_source(item, 0);
            if items
                .iter()
                .any(|i| matches!(&i.event, Entry::Withdrawn { source: s } if *s == source))
            {
                return Ok(Some(withdraw(&mut session, seq)));
            }
        }
        let mut requests = Requests::default();
        requests.files.restore(session.read()).map_err(storage)?;
        match requests
            .resolve(text, &key, || Ok(db.entries(&key)?))
            .map_err(|_| Failure::new(Exit::Session, "Cannot verify the requested message."))?
        {
            Resolution::Ask { matches, proposed } => Ok(Some(Event::ForgetQuestion {
                id: 1,
                matches,
                proposed,
            })),
            Resolution::Withdraw(seq) => Ok(Some(withdraw(&mut session, seq))),
            Resolution::Ordinary | Resolution::Cancel => Ok(None),
        }
    }
    fn open(
        &self,
        dir: &Path,
        options: Options,
        start: Start,
        folder: Folder,
        events: SyncSender<session::Input>,
    ) -> Result<Bridge, Failure> {
        open::open(self, dir, &options, start, folder, events)
    }
}

#[test]
fn runtime_open_reports_the_host_cause_and_redacts_credentials() {
    let worker = psys_runtime::Error::Failure("previous worker still running".into());
    let Failure(code, message) = runtime_failure(worker, &[]);
    assert_eq!(code, Exit::Session);
    assert_eq!(message, "previous worker still running");

    let error = psys_runtime::Error::from(psys_runtime::host::session::Error::Sequence);
    let Failure(code, message) = runtime_failure(error.clone(), &[]);
    assert_eq!(code, Exit::Session);
    assert_eq!(message, error.to_string());
    assert_eq!(message, "The session entries are out of order.");
    assert!(!message.contains("Failure("));
    assert!(!message.contains("Sequence"));

    let error = psys_runtime::Error::Failure("rejected private-marker".into());
    let Failure(_, message) = runtime_failure(error, &["private-marker".into()]);
    assert!(message.contains("rejected"));
    assert_eq!(message, "rejected [redacted]");
    assert!(!message.contains("private-marker"));
}

#[test]
fn journal_path_errors_reach_the_cli_without_arbitrary_details() {
    for message in [
        "Session file was deleted or moved. Saving stopped.",
        "Session file was replaced. Saving stopped.",
    ] {
        let Failure(code, shown) = storage(StoreError::Unsure(message.into()));
        assert_eq!(code, Exit::Session);
        assert_eq!(shown, message);
    }
    let Failure(_, shown) = storage(StoreError::Unsure("/private/data".into()));
    assert_eq!(shown, "session storage unavailable");
}
