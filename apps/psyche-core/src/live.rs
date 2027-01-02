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
    rules: &Arc<psys_behavior::habits::Habits>,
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
                    Some("opened" | "model_changed") => self.via.attach(&mut envelope),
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
        mut folder: Folder,
        events: SyncSender<session::Input>,
    ) -> Result<Bridge, Failure> {
        let product = self.product()?;
        let engines = product.engines(options.engines.as_deref())?;
        let declared = product.declared(options.engines.as_deref())?;
        let mut spaces = match &declared {
            Some(declared) => declared.spaces()?,
            None => vec![],
        };
        let field_on = product.field(options.engines.as_deref())?;
        crate::declared::spaces::check(&spaces, &product.members())?;
        // A village that is off leaves no word in anything the model or the person is shown.
        let village_on = product.village(options.engines.as_deref())?;
        let mut watched: Vec<_> = spaces.iter().map(|space| space.id.clone()).collect();
        if village_on && watched.iter().all(|id| id != crate::declared::VILLAGE) {
            watched.push(crate::declared::VILLAGE.into());
        }
        let check_ins = product.check_ins();
        let checks =
            crate::project::wanted(switch_set("PSYCHE_PROJECT_CHECK")?, product.owner.product());
        let credentials = config::gateway().map_err(|e| Failure::new(Exit::Config, e))?;
        let calls = Calls::from_env().map_err(|e| Failure::new(Exit::Config, e))?;
        calls.probe().map_err(|e| Failure::new(Exit::Config, e))?;
        let windows =
            crate::windows::Windows::from_env().map_err(|e| Failure::new(Exit::Config, e))?;
        let recall_chars = config::recall_chars(std::env::var_os("PSYCHE_RECALL_CHARS").as_deref())
            .map_err(|e| Failure::new(Exit::Config, e))?;
        let extract_sources =
            config::extract_sources(std::env::var_os("PSYCHE_EXTRACT_SOURCE_FILTER").as_deref())
                .map_err(|e| Failure::new(Exit::Config, e))?;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let mut hidden = credentials
            .map(config::Gateway::into_hidden)
            .unwrap_or_default();
        hidden.extend(calls.hidden());
        config::mask_keychain(&mut hidden).map_err(|e| Failure::new(Exit::Config, e))?;
        let dedicated = psys_model::judgment::JudgmentGateway::from_env()
            .map_err(|e| Failure::new(Exit::Config, e))?;
        if let Some(key) = dedicated.as_ref().and_then(|gateway| gateway.hidden())
            && config::mask_credential(key)
        {
            hidden.push(key.to_owned());
        }
        if let Some(key) = crate::stencil::pass().map(crate::stencil::Pass::hidden)
            && config::mask_credential(key)
        {
            hidden.push(key.to_owned());
        }
        if let Some(service) = crate::opengateway::service()
            && config::mask_credential(service.hidden())
        {
            hidden.push(service.hidden().to_owned());
        }
        let setting = std::env::var_os(crate::database::SETTING);
        let named = options
            .session
            .as_deref()
            .map(|name| index::session(&product.owner, name));
        let crate::seat::Selected {
            seat,
            policy,
            index: durable,
            views,
            corpus,
            db,
            place,
            collection: journal_place,
        } = rt
            .block_on(crate::seat::select_for_chat(
                dir,
                setting.as_deref(),
                &mut hidden,
            ))
            .map_err(|Failure(code, cause)| {
                Failure(
                    code,
                    crate::forget::unreachable(cause, dir, named.as_ref(), false),
                )
            })?;
        let durable = durable.map(Arc::new);
        // A client that fixes its own tools brings its own sources too.
        let connected = match self.bridge_scope {
            Some(_) => Default::default(),
            None => crate::connections::Connections::load()?,
        };
        let stores = rt.block_on(crate::originals::Stores::open(
            &connected,
            place.as_ref(),
            &db,
            &product.owner,
        ))?;
        if let Some(declared) = &declared {
            // A space that was made as fiction never opens as real, nor the reverse.
            let known = declared.known(seat.as_ref(), views.clotho.as_ref(), &product.owner);
            declared.settle(&rt.block_on(crate::seat::announced(known))?)?;
        }
        let name = options
            .session
            .clone()
            .unwrap_or_else(|| format!("s{}-{}", Wall.now().0, std::process::id()));
        let key = index::session(&product.owner, &name);
        let selected = options.mode.map(|mode| match mode {
            WorkMode::Plan => crate::protocol::WorkMode::Plan,
            WorkMode::Default => crate::protocol::WorkMode::Default,
        });
        let mode_note = selected.map(crate::workflow::mode_note);
        let pieria = engines.iter().any(|name| name == "pieria");
        let switches = product.switches()?;
        let off = switches.off(pieria);
        if !pieria && !switches.named().is_empty() {
            eprintln!(
                "psyche: {} has no effect without the lachesis engine. Add lachesis to --engines or PSYCHE_ENGINES",
                switches.named().join(", ")
            );
        }
        let moirai = engines.iter().any(|name| name == "moirai");
        let own_side = pieria && {
            let parts = product.parts(false)?;
            parts.self_preference_and_growth || parts.mood_and_closeness
        };
        // A bridge host grants its own fixed tools and never the whole account.
        let bridged = self.bridge_scope.is_some();
        let unconfined = folder.unconfined;
        let approvals = product.approvals;
        let reach = match approvals {
            _ if unconfined && !bridged => Reach::Full,
            Approvals::Workspace => Reach::Workspace,
            Approvals::Every => Reach::Confined,
        };
        let contexts = Arc::new(crate::contexts::Contexts::new(
            &product.packs,
            &product.agent,
        )?);
        // A client that fixes its own tools gets none of the others.
        let servers = if bridged {
            Vec::new()
        } else {
            crate::external::servers(&product.mcp_servers)?
        };
        let connect = |folder: &str| {
            psys_kit::external::External::new(servers.clone(), folder)
                .map_err(|cause| Failure::new(Exit::Config, cause))
        };
        let external = connect(&folder.path)?;
        let scenarios = !bridged && std::env::var_os(crate::scenarios::INSIDE).is_none();
        let prepare = |items: &[Item], addition_bytes, via: Option<&str>| {
            let model = match recorded(items) {
                Some(saved) => saved.model,
                None => {
                    let default = product.agent.model.as_deref();
                    config::model_with_default(options.model.as_deref(), default)
                        .map_err(|e| Failure::new(Exit::Config, e))?
                        .model
                }
            };
            let calls = switch::opening(&calls, &model, via)?;
            let mut tools = reach.tools();
            if moirai {
                tools.extend(crate::memory::tools());
            }
            tools.push(crate::status::tool());
            tools.push(crate::guide::manual().tool());
            if crate::git::in_use() {
                tools.push(psys_kit::forge::tool());
            }
            if stores.is_some() {
                tools.push(psys_kit::originals::tool());
            }
            if connected.browser.is_some() {
                tools.push(psys_kit::browser::tool());
            }
            if connected.desktop.is_some() {
                tools.push(psys_kit::desktop::tool());
            }
            if scenarios {
                tools.push(psys_kit::scenario::tool());
            }
            if own_side {
                tools.push(crate::pieria::persona::tool());
            }
            let mut opening = settings(
                (product, &calls),
                &key,
                &options,
                &folder,
                items,
                addition_bytes,
                tools,
            )?;
            if items.is_empty() {
                // The model can belong to another provider than the settings.
                if let Some(format) = calls.chat_format() {
                    opening.format = format;
                }
                // A short name of its own model means the same one.
                if let Some(Endpoint::Service(service)) = calls.chat_endpoint()
                    && let Some(name) = service.serves(&opening.model)
                {
                    opening.model = name.into();
                }
                for absent in rt.block_on(external.offer(&mut opening, items)) {
                    eprintln!("psyche: tool server {absent}");
                }
                if let Some(names) = &product.agent.tools {
                    opening.tools.retain(|tool| names.contains(&tool.name));
                    opening.grant.tools.retain(|tool| names.contains(tool));
                }
            }
            if self.bridge_scope.is_some() {
                if opening.grant.folder != folder.path || !engines.is_empty() {
                    return Err(Failure::new(Exit::Session, "incompatible bridge session"));
                }
                opening.tools.retain(|t| crate::t3::Scope::allows(&t.name));
                opening.grant.tools.retain(|t| crate::t3::Scope::allows(t));
            }
            let plan = calls
                .plan(
                    opening.format,
                    &opening.model,
                    &opening.effort,
                    opening.thinking.as_ref(),
                    opening.max_output,
                )
                .map_err(|e| Failure::new(Exit::Config, e))?;
            if items.is_empty() {
                routes::describe(&plan, &mut opening);
            }
            let behavior = if items.is_empty() && pieria && options.instructions.is_none() {
                let goal = matches!(start, Start::Run(_));
                Some(product.behavior(&opening.tools, goal, village_on)?)
            } else {
                None
            };
            // The kit's tool ceiling applies even when instructions are disabled.
            let worker = if pieria || product.agent.worker.is_some() {
                let mut worker = product.worker(&opening.tools)?;
                if !pieria {
                    worker.fixed.clear();
                }
                Some(worker)
            } else {
                None
            };
            // A client that fixes its own tools also fixes what its agent does.
            let kits = if self.bridge_scope.is_none() {
                contexts.workers(&opening.tools, pieria)?
            } else {
                Default::default()
            };
            let mut kit = None;
            if items.is_empty() && self.bridge_scope.is_none() {
                let goal = matches!(start, Start::Run(_));
                kit = contexts.open(&product.agent, &mut opening, &kits, goal);
                if product.code_mode {
                    psys_kit::code_mode::offer(&mut opening, psys_kit::code_mode::program_tool);
                }
            }
            known_tools(&folder.child_allow, &opening, &external)?;
            Ok::<_, Failure>((opening, (calls, plan), behavior, worker, (kits, kit)))
        };
        let mut fresh = None;
        let store = match db.resume(&key) {
            Ok(store) => store,
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound && !matches!(start, Start::Resume) =>
            {
                // Validate before reserving a durable name for a new session.
                fresh = Some(prepare(&[], None, None)?);
                db.create(&key)
                    .map_err(|e| Failure(Exit::Session, e.to_string()))?
            }
            Err(e) => return Err(Failure(Exit::Session, e.to_string())),
        };
        let mut store = Locked::new(store, folder.files.clone());
        let gate = hands::gate();
        let journal = rt
            .block_on(Session::open(key.clone(), RunId(1), &gate, store.clone()))
            .map_err(storage)?;
        let items = journal.items().map_err(storage)?.to_vec();
        let addition_bytes = recorded_addition_bytes(journal.read())?;
        folder.files.restore(journal.read()).map_err(storage)?;
        let via = switch::Via::recorded(journal.read());
        if index::parent(&items).is_some() {
            return Err(Failure::new(Exit::Session, "resume the parent session"));
        }
        let exclusions = psys_kit::exclusions::Exclusions::open_with_log(dir, &key.owner, policy)
            .map_err(|cause| Failure::new(Exit::Session, cause))?;
        let mut update = if items.is_empty() {
            None
        } else {
            crate::guides::on_resume(&items, &folder.guides)
        };
        // A client that fixes its own tools has no use for the folder's map.
        let map_note = self
            .bridge_scope
            .is_none()
            .then(|| crate::map::on_open(&items, folder.path.as_ref()))
            .flatten();
        let pending_answer = items.last().is_some_and(|item| {
            psys_session_journal::publication::Publication::pending(journal.read(), item.run)
        });
        drop(journal);
        let resumed = !items.is_empty();
        let (opening, routes, behavior, worker_opening, (kit_workers, kit)) = match fresh {
            Some(fresh) => fresh,
            None => {
                let via = via.as_ref().and_then(|(_, via)| via.as_deref());
                prepare(&items, addition_bytes, via)?
            }
        };
        let (chosen, routes) = routes;
        // Instructions that replace the agent's also replace its kit's.
        let kit = kit.filter(|_| options.instructions.is_none());
        if items.is_empty()
            && (behavior.is_some() || kit.is_some())
            && !folder.instructions.fixed.is_empty()
        {
            store.addition_bytes = Some(folder.instructions.fixed.len());
        }
        let active = pending_answer
            || items.last().is_some_and(|last| {
                let mut run = items.iter().rev().take_while(|i| i.run == last.run);
                !run.clone().any(|i| matches!(i.event, Entry::Ended { .. }))
                    && run.any(|i| matches!(i.event, Entry::Words(_) | Entry::Loop(_)))
            });
        let skills: Vec<_> = options
            .skills
            .into_iter()
            .map(|(_, skill)| skill)
            .filter(|skill| !opening.fixed.contains(skill))
            .collect();
        if active && (options.mode.is_some() || !skills.is_empty()) {
            return Err(Failure::new(
                Exit::Session,
                "finish the active turn before changing mode or requesting skills",
            ));
        }
        // Only host note names select policy. No model or note text can grant access.
        use psys_harness::Reach as Standing;
        let standing = match options.mode {
            Some(WorkMode::Plan) => Standing::Look,
            Some(WorkMode::Default) => Standing::Act,
            None => crate::door::standing(&items).reach,
        };
        let plan = standing != Standing::Act;
        let planning = psys_kit::hands::PlanMode::new(plan);
        if standing == Standing::Probe {
            planning.probe();
        }
        let allowed = contexts.allowed(&product.agent);
        let unattended_shell = !plan
            && matches!(start, Start::Run(_))
            && (reach == Reach::Workspace
                || folder
                    .child_allow
                    .iter()
                    .any(|n| n == "all" || n == "shell"));
        let workspace = match approvals {
            Approvals::Every => None,
            Approvals::Workspace => Some(hands::Workspace::at(Path::new(&opening.grant.folder))?),
        };
        let gate = match &self.bridge_scope {
            Some(scope) => scope.gate(&key, plan, allowed, workspace),
            None => hands::external_gate(
                key.clone(),
                std::mem::take(&mut folder.child_allow),
                planning.clone(),
                allowed,
                workspace,
                external.read_only(),
            ),
        };
        let affinity = affinity(dir, &opening.affinity.name)?;
        let windows = windows.through(routes.chat.as_ref());
        let model_advice = routes.advice();
        let tiers = Arc::new(tiers::Tiers::open(dir, routes, &affinity)?);
        let collection = corpus.map(crate::corpus::Collection::new);
        let witness = collection
            .as_ref()
            .map(|all| all.witness(&key, &items, &db));
        let recalled = witness
            .clone()
            .map(|witness| crate::corpus::recall::Recall {
                witness,
                key: key.clone(),
            });
        let judgments = dedicated.map(|gateway| {
            Arc::new(judgments::route(
                (gateway, crate::accessory::receipts(dir, &key.owner)),
                &key,
                &tiers,
                self.judgments.clone(),
                seat.clone(),
                witness.clone(),
            ))
        });
        let parent = key.clone();
        let writer = Arc::downgrade(&store.file);
        let sessions = db.clone();
        // Every connection of this session gets the same guidance and leaves
        // out the same private details.
        let wrap = {
            let (exclusions, db, key) = (exclusions.clone(), db.clone(), key.clone());
            let affinity = opening.affinity.clone();
            move |gateway| {
                let model = psys_kit::children::ChildGuidance {
                    gateway,
                    parent: affinity.clone(),
                };
                let model = exclusions.wrap(affinity.clone(), db.clone(), key.clone(), model);
                Arc::new(model) as Arc<dyn psys_outlets::model::Model>
            }
        };
        let connections = Arc::new(switch::Switch::new(
            (calls.clone(), chosen),
            tiers.clone(),
            &opening,
            &affinity,
            windows.clone(),
            Box::new(wrap),
        ));
        store.via.set(connections.now().name());
        let via = store.via.clone();
        let windows = {
            let connections = connections.clone();
            windows.following(move || connections.now().provider())
        };
        let model = psys_runtime::Routes::model(connections.as_ref(), &key);
        let shift = options
            .world_at
            .map(|at| crate::clotho::Shift::to(At(at), Wall.now()))
            .unwrap_or_default();
        let savings = crate::accessory::savings(dir, &key);
        let refusals = crate::stencil::refusals(savings.clone());
        let judgments::Judges {
            judge,
            pass: pass_judge,
            adviser,
        } = judgments::judge(
            judgments.clone(),
            (
                &tiers,
                &opening,
                crate::accessory::receipts(dir, &key.owner),
                &refusals,
            ),
            seat.clone(),
            key.owner.clone(),
            witness,
        );
        let bench = crate::pieria::host::Bench {
            judge,
            last: Default::default(),
        };
        let judges: Arc<dyn psys_behavior::host::Judges> = Arc::new(bench.clone());
        let cast = crate::pieria::people::Cast::new(
            product,
            pieria,
            seat.clone(),
            exclusions.clone(),
            views.clone(),
        )?
        .judged_by(judges.clone());
        let village = if village_on {
            load_village(
                JournalTalks {
                    db: db.clone(),
                    key: key.clone(),
                    writer,
                },
                seat.clone(),
                tiers.profile(CallKind::World),
                shift,
                cast.clone(),
            )?
        } else {
            Village::default()
        };
        if village_on && declared.is_some() && village.worker.is_none() {
            let why = "the declared space village needs its people in cradle.json";
            return Err(Failure::new(Exit::Config, why));
        }
        if field_on {
            spaces.push(crate::declared::field(Path::new(&opening.grant.folder)));
        }
        let mut kernel = psys_world::space::Kernel::default();
        let mut attached = crate::declared::spaces::Attached::default();
        let wake = Arc::new(tokio::sync::watch::channel(()).0);
        let members = tiers.members(&spaces);
        let home = config::home().map_err(|e| Failure::new(Exit::Config, e))?;
        if !spaces.is_empty() {
            let folder = Path::new(&opening.grant.folder);
            let may_read = opening.grant.tools.iter().any(|tool| tool == "read");
            let ground = crate::declared::spaces::Ground {
                seat: seat.clone(),
                home: &key.owner,
                members: product.members(),
                cast: &cast,
                profile: tiers.profile(CallKind::World),
                models: &members,
                meetings: tiers.profile(CallKind::WorldMeeting),
                files: home.clone(),
                folder: may_read.then_some(folder),
                exclusions: exclusions.clone(),
                sieve: (adviser.clone())
                    .map(|judge| Arc::new(crate::clotho::sieve::Sifter(judge)) as _),
                links: declared.as_ref().map_or(&[], |declared| declared.links()),
                receipts: tiers.receipts.clone(),
                wake: Arc::downgrade(&wake),
            };
            let attaching = ground.attach(&mut kernel, &spaces, Wall.now());
            attached = rt.block_on(crate::seat::announced(attaching))?;
        }
        let routes = connections.clone();
        let mut parts = Parts::new(model, gate, move |requested| {
            if requested == &parent {
                return Ok(store.clone());
            }
            if requested.owner != parent.owner {
                return Err(StoreError::Unsure("child owner differs from parent".into()));
            }
            // The runtime supplies the recorded child key again on recovery.
            // Only a missing file permits creation. Never replace a busy journal.
            let child = match sessions.resume(requested) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => sessions.create(requested),
                other => other,
            };
            child
                .map(|file| Locked {
                    child: Some(routes.clone()),
                    ..Locked::new(file, Default::default())
                })
                .map_err(|e| StoreError::Unsure(e.to_string()))
        });
        parts.routes = Some(connections.clone());
        // One command ends with its answer. Anyone else stays to choose again.
        let outlive_outage = !matches!(start, Start::Run(_));
        parts.outlive_outage = outlive_outage;
        let interactive = options.interactive && !bridged;
        parts.interactive_preview = interactive;
        // It also has no later request that a prepared summary could serve.
        parts.early_summary = outlive_outage;
        let lanes = crate::accessory::receipts(dir, &key.owner);
        if let Some(pass) = crate::stencil::pass() {
            parts.relevance = pass.relevance(lanes.clone(), refusals.clone());
            psys_kit::hands::use_web(pass.web(lanes.clone(), refusals));
        } else {
            psys_kit::hands::use_web(psys_kit::hands::WebAccess {
                receipts: Some(lanes.clone()),
                ..Default::default()
            });
        }
        let folded =
            psys_kit::outline::Folded::new(parts.relevance.clone()).judged(adviser.clone());
        parts.outline = Some(Arc::new(
            folded
                .reporting(savings.clone())
                .control(crate::stencil::control()),
        ));
        parts.private_model = Some(tiers.periodic());
        parts.line = tiers.line.clone();
        if pieria {
            parts.selector = Some(Arc::new(crate::pieria::evidence::Selection {
                key: key.clone(),
                windows: windows.clone(),
            }));
        }
        parts.context_window = windows.setting;
        let worker = hands::hands(key.clone(), &opening.grant.folder, dir, reach)?;
        parts.child_hands = Some(hands::children(&opening.grant, dir, reach)?);
        parts.child_tools = psys_kit::hands::child_tool;
        if psys_kit::code_mode::offered(&opening) {
            hands::code_mode(&mut parts)?;
        }
        parts.classify = hands::classify;
        let read_only = external.read_only();
        parts.classify_call = Some(Arc::new(move |tool, args| read_only.kind(tool, args)));
        parts.child_model = Some(contexts.efforts(connections.worker_model()));
        parts.child_connection = Some(connections.child_connection());
        if self.bridge_scope.is_none() {
            parts.guards = Some(psys_runtime::WorkGuards {
                edits: |tool| matches!(tool, "write" | "edit"),
                runs: |tool| tool == "shell",
                verify: unattended_shell,
            });
        }
        let mut plugs = psys_outlets::outlets::Plugs::default();
        parts.seat = Some(seat.clone());
        let list = psys_kit::work_list::WorkList::new(db.clone(), key.clone(), &items);
        let noted = Arc::new(noted::Noted::new(events.clone()));
        let advisor = psys_kit::advisor::Advisor::new(db.clone(), key.clone(), {
            let noted = noted.clone();
            move |run, about, text| noted.tell(run, about, text)
        });
        let advisor = Arc::new(advisor.reviewed(adviser.clone()));
        parts.advisor = Some(advisor.clone());
        parts.unfinished = Some({
            let (list, planning) = (list.clone(), planning.clone());
            Arc::new(move |cx| {
                let (room, mut work) = list.outstanding(cx);
                // Planning cannot do the work, so its answer stands.
                if planning.on() {
                    work.iter_mut().for_each(|item| item.hold = false);
                }
                (room, work)
            })
        });
        let standing = Arc::new(std::sync::OnceLock::new());
        let worker = psys_kit::actions::wrap(
            worker,
            db.clone(),
            key.clone(),
            Arc::new(crate::memory::Memory {
                seat: seat.clone(),
                enabled: moirai,
                rules: standing.clone(),
            }),
        );
        let worker =
            psys_kit::look_back::counted(worker, db.clone(), key.clone(), Some(savings.clone()));
        // Memory and its recall index follow a deletion at once.
        let refresh: delete::Refresh = {
            let (owner, index) = (key.owner.clone(), durable.clone());
            let (seat, past) = (seat.clone(), db.clone());
            Arc::new(move |lines| {
                let (owner, index) = (owner.clone(), index.clone());
                let (seat, past) = (seat.clone(), past.clone());
                Box::pin(async move {
                    crate::memory::deleted(seat, past, &owner, &lines, index.as_deref())
                        .await
                        .is_ok()
                })
            })
        };
        let worker = delete::wrap(worker, db.clone(), key.clone(), Some(refresh));
        let worker = crate::directory::wrap(worker, seat.clone(), key.owner.clone());
        let worker = psys_kit::guide::wrap(worker, crate::guide::manual());
        let hands = list.wrap(worker);
        // The engines start later. The tool finds them once they have.
        let status = Arc::new(crate::status::Status::default());
        let hands = contexts.wrap(crate::status::wrap(hands, status.clone()));
        let tidying = Arc::new(crate::pieria::persona::Tidying::default());
        let hands = crate::pieria::persona::wrap(hands, tidying.clone());
        let hands = psys_kit::provider_auth::wrap(
            hands,
            db.clone(),
            key.clone(),
            Arc::new(crate::provider_auth::Accounts::new({
                let connections = connections.clone();
                Arc::new(move || connections.now().provider())
            })),
        );
        let hands = psys_kit::forge::wrap(
            hands,
            db.clone(),
            key.clone(),
            Arc::new(crate::git::agent::Desk::new(
                format!("{}/{}", product.agent.id, key.name),
                opening.grant.folder.clone().into(),
                reach == Reach::Full,
            )),
        );
        let hands =
            crate::originals::agent::wrap(hands, stores.clone(), seat.clone(), key.owner.clone());
        let seen = stores.as_ref().and_then(|stores| stores.capture.clone());
        let seen = seen.zip(journal_place).map(|(store, place)| {
            Arc::new(crate::screens::Seen {
                store,
                db: db.clone(),
                key: key.clone(),
                journal: place.seat,
            })
        });
        let screens =
            crate::screens::Screens::new(&connected, seen, &product.agent.id, adviser.clone());
        let hands = screens.wrap(hands, &db, &key);
        let scenarios = crate::scenarios::Scenarios::open(&crate::scenarios::Here {
            product,
            connected: &connected,
            approvals,
            sessions: dir,
            folder: opening.grant.folder.clone().into(),
            model: (opening.model.clone(), opening.effort.clone()),
        })?;
        let scenarios = Arc::new(scenarios);
        let hands = psys_kit::scenario::wrap(
            hands,
            db.clone(),
            key.clone(),
            Arc::new(crate::scenarios::Desk(scenarios.clone())),
        );
        // A saved session's programs start in the folder it recorded.
        let external = if opening.grant.folder == folder.path {
            external
        } else {
            connect(&opening.grant.folder)?
        };
        if !bridged {
            external.serve_programs(&mut parts);
            // Only a child that the model delegates to gets a copy, never a program.
            let plain = parts.child_hands.clone().expect("bound above");
            let copies = psys_kit::copies::Copies::new(
                // Nothing is made before a child needs one, so no folder of
                // Psyche's own is needed to open a session.
                config::home()
                    .unwrap_or_else(|_| dir.to_path_buf())
                    .join("copies"),
                &affinity,
                planning.clone(),
            );
            parts.child_hands = Some(hands::copying(plain, dir, reach, copies)?);
        }
        // Programs were bound above, and they hold their results whole.
        parts.child_hands = (parts.child_hands.take())
            .map(|bind| psys_kit::look_back::children(bind, db.clone(), Some(savings.clone())));
        let placer = adviser.clone().map(|judge| {
            Arc::new(placing::Placer {
                judge,
                choose: connections.worker_model(),
                opening: opening.clone(),
                told: Default::default(),
            })
        });
        // One command has no next answer that another effort could serve.
        if let Some(judge) = adviser.clone().filter(|_| outlive_outage) {
            let (db, key, noted) = (db.clone(), key.clone(), noted.clone());
            parts.turn_observer = Some(Arc::new(depth::Depth(Arc::new(depth::Asks {
                judge,
                opening: opening.clone(),
                journal: Box::new(move || Some(db.entries(&key).ok()?.items)),
                tell: Box::new(move |run, text, effort| {
                    let about = psys_kit::advisor::About::Turn;
                    noted.suggest(run, about, text, Some(effort));
                }),
                told: Default::default(),
            }))));
        }
        let goals = Arc::new(if bridged {
            crate::goals::Goals::default()
        } else {
            let (db, children, key) = (db.clone(), db.clone(), key.clone());
            let folder = std::path::PathBuf::from(&opening.grant.folder);
            // Every conversation of the project reads the same pages.
            let project = psys_kit::project::top(&folder);
            let methods = product.methods();
            crate::goals::Goals::new(crate::goals::Desk {
                seat: seat.clone(),
                owner: key.owner.clone(),
                folder,
                pages: {
                    let (methods, project) = (methods.clone(), project.clone());
                    Box::new(move |name| crate::workflow::page(&methods, &project, name))
                },
                methods: Box::new(move |name| crate::workflow::steps(&methods, &project, name)),
                journal: Box::new(move || {
                    let entries = db
                        .entries(&key)
                        .map_err(|e| format!("The journal cannot be read: {e:?}"))?;
                    Ok(entries.items)
                }),
                placer: placer.clone(),
                worker: {
                    let dir = dir.to_path_buf();
                    Box::new(move |child| {
                        let unread = |e: &dyn std::fmt::Debug| {
                            format!("The journal of a child cannot be read: {e:?}")
                        };
                        if psys_kit::children::in_copy(&dir, child).map_err(|e| unread(&e))? {
                            return Ok(None);
                        }
                        let entries = children.entries(child).map_err(|e| unread(&e))?;
                        Ok(Some(entries.items))
                    })
                },
                now: || Wall.now(),
            })
        });
        // A goal that cannot be read must not keep the conversation closed.
        let goal_note = rt.block_on(goals.load()).unwrap_or_else(|cause| {
            eprintln!("psyche: The open goals cannot be read. {cause}");
            None
        });
        let goal_note = goal_note.filter(|text| {
            let last = items.iter().rev().find_map(|item| match &item.event {
                Entry::Note(name, note) if name == crate::goals::NOTE => Some(note.text.as_str()),
                _ => None,
            });
            crate::goals::news(last, text)
        });
        parts.hands = Some(external.wrap(hands, key.clone()));
        let pieria_error = |cause: &str| Failure::new(Exit::Session, cause);
        let desk: Arc<dyn psys_behavior::host::Host> =
            Arc::new(crate::pieria::host::Desk(exclusions.clone()));
        let talk = Arc::new(crate::pieria::host::Talk {
            db: db.clone(),
            key: key.clone(),
            exclusions: exclusions.clone(),
        });
        let rows = psys_behavior::host::Store::new(seat.clone());
        let questions = if switches.decisions && pieria {
            let questions = Arc::new(crate::pieria::questions::open(
                seat.clone(),
                key.owner.clone(),
                &opening.grant.folder,
                exclusions.clone(),
            ));
            rt.block_on(crate::seat::announced(questions.open()))
                .map_err(pieria_error)?;
            Some(questions)
        } else {
            None
        };
        let working = product.works(matches!(start, Start::Run(_)));
        let mut postman =
            crate::pieria::reports::Postman::new(dir, &key, db.clone(), events.clone());
        // One command ends with its own turn.
        postman.stays = outlive_outage;
        let postman = Arc::new(postman);
        let engine = pieria
            .then(|| -> Result<_, Failure> {
                let rules = switches.adaptation.is_some() || switches.contacts.is_some();
                let core = psys_behavior::lachesis::Core {
                    store: rows,
                    host: desk,
                    talk: talk.clone(),
                    judges,
                    key: key.clone(),
                    origin: postman.origin.clone(),
                };
                let settings = psys_behavior::lachesis::Settings {
                    parts: product.parts(rules)?,
                    reach: psys_behavior::habits::Reach {
                        agent: product.behaves(),
                        project: Some(psys_kit::project::id(&opening.grant.folder)),
                    },
                    repetitions: switches.adaptation,
                    contacts: switches.contacts,
                    temper: Product::temper()?,
                };
                let engine = psys_behavior::lachesis::Lachesis::new(core, settings);
                rt.block_on(crate::seat::announced(engine.open()))
                    .map_err(pieria_error)?;
                engine.register(&mut plugs, !working);
                Ok(engine)
            })
            .transpose()?;
        if !bridged {
            let (planning, goals) = (planning.clone(), goals.clone());
            let engine = engine.clone();
            let (talks, parent, noted) = (db.clone(), key.clone(), noted.clone());
            parts.child_brief = Some(Arc::new(move |items, spec| {
                // The child starts as it was asked, without waiting for this.
                if let Some(placer) = placer.clone().filter(|_| placing::open(spec))
                    && let Some(run) = items.last().map(|item| item.run)
                {
                    let (talks, parent, noted) = (talks.clone(), parent.clone(), noted.clone());
                    let (items, spec) = (items.to_vec(), spec.clone());
                    tokio::spawn(async move {
                        let sources = psys_kit::advisor::Advisor::sources(&talks, &parent, run);
                        if let Some(text) = placer.child(&spec, &items, sources).await {
                            noted.tell(run, psys_kit::advisor::About::Turn, &text);
                        }
                    });
                }
                let (planning, goals, contexts) =
                    (planning.clone(), goals.clone(), contexts.clone());
                let engine = engine.clone();
                Box::pin(async move {
                    let rules = match &engine {
                        Some(engine) => engine.held().await.unwrap_or_else(|cause| {
                            eprintln!("psyche: A child starts without the rules. {cause}");
                            Default::default()
                        }),
                        None => Default::default(),
                    };
                    let kit = |kind: &str| contexts.page(kind);
                    crate::door::brief(items, spec, &planning, &goals, &rules, &kit).await
                })
            }));
        }
        if let Some(engine) = &engine {
            let engine = engine.clone();
            advisor.follow(move || {
                let engine = engine.clone();
                Box::pin(async move {
                    engine.approved().await.unwrap_or_else(|cause| {
                        eprintln!("psyche: An answer was not compared with the rules. {cause}");
                        vec![]
                    })
                })
            });
        }
        let adaptation = engine.as_ref().and_then(|engine| engine.habits.clone());
        if let Some(rules) = &adaptation {
            // Nothing else fills it.
            let _ = standing.set(rules.clone());
        }
        // What the person asked to be called, and not the fixed owner of the records.
        let called = match engine.as_ref().and_then(|engine| engine.persona.clone()) {
            Some(persona) => {
                let state = rt.block_on(crate::seat::announced(persona.state(Wall.now())));
                state.map_err(pieria_error)?.name
            }
            None => None,
        };
        let contacts = match engine.as_ref().and_then(|engine| engine.room.clone()) {
            Some(room) => Some(Arc::new(crate::pieria::contacts::Contacts {
                room,
                agent: key.owner.clone(),
                folder: Path::new(&opening.grant.folder).canonicalize()?,
                may_read: opening.grant.tools.iter().any(|tool| tool == "read"),
                exclusions: exclusions.clone(),
                postman: postman.clone(),
            })),
            None => None,
        };
        // News needs a space that the product declared, and a person who wants to be told
        // anything at all. What the field of the coding agent finds goes to the memory alone.
        let news = match engine.as_ref().and_then(|engine| engine.room.clone()) {
            Some(room)
                if outlive_outage
                    && !field_on
                    && !(attached.watching.is_empty() && attached.meeting.is_empty()) =>
            {
                let ground = crate::pieria::notices::Ground {
                    seat: seat.clone(),
                    host: Arc::new(crate::pieria::host::Desk(exclusions.clone())),
                    talk: talk.clone(),
                    judges: Arc::new(bench.clone()),
                    agent: product.behaves(),
                    room,
                };
                let open = crate::pieria::notices::open(ground);
                Some(
                    rt.block_on(crate::seat::announced(open))
                        .map_err(pieria_error)?,
                )
            }
            _ => None,
        };
        if let Some(news) = &news {
            let untold = psys_behavior::notices::Untold(news.clone());
            plugs.heard.push(Box::new(untold));
        }
        tidying.bind(
            engine.as_ref().and_then(|engine| engine.persona.clone()),
            seat.clone(),
            key.owner.clone(),
            moirai,
            working,
        );
        let mut mind = None;
        // Only what somebody watches or keeps in Git brings memories from outside of every
        // conversation.
        let learning = moirai && crate::git::in_use();
        let shelves = stores.as_ref().filter(|_| moirai);
        let shelves = shelves.map(|stores| stores.shelves(&connected, &exclusions));
        let shelves = shelves.unwrap_or_default();
        let originals = learning
            || !shelves.is_empty()
            || field_on
            || (declared.as_ref()).is_some_and(|declared| declared.watches());
        let originals = originals.then(|| {
            let seat = seat.clone();
            let spoken = Arc::new(crate::originals::spoken::Spoken::new(db.clone()));
            let originals = psys_cognition::mind::external::Originals::new(seat);
            Arc::new(originals.with_own_words(spoken))
        });
        let talks: Arc<dyn psys_outlets::past::Past> = Arc::new(db.clone());
        let past = match &originals {
            Some(originals) => Arc::new(psys_cognition::mind::external::WithOriginals {
                talks: talks.clone(),
                originals: originals.clone(),
            }),
            None => talks.clone(),
        };
        let mut hygiene = None;
        let mut short_facts = None;
        if moirai {
            rt.block_on(crate::seat::announced(seat.start("moirai")))
                .map_err(|_| Failure::new(Exit::Session, Module::Mnemosyne.cause()))?;
            // The folder this session recorded, not the one it is resumed from.
            let workspace =
                crate::memory::workspace::scope(&db, &opening.grant.folder, originals.clone())
                    .ok_or_else(|| Failure::new(Exit::Session, "session has no folder"))?;
            if switch_or("PSYCHE_MIND", true)? {
                let watched = |models, embed, local| match &recalled {
                    Some(told) => told.watch(models, embed, local),
                    None => models,
                };
                let own = |remote: Option<Arc<dyn psys_outlets::embed::Embed>>| {
                    use crate::{corpus::recall::LOCAL, opengateway::ACCOUNT};
                    let embed = if remote.is_some() { ACCOUNT } else { LOCAL };
                    // A typed judge takes the place of the local one.
                    let local = RecallModels::local(judgments.is_none(), remote)?;
                    let local = watched(local, Some(embed), Some(LOCAL));
                    Ok::<_, Failure>(match crate::stencil::pass().zip(pass_judge.clone()) {
                        Some((pass, judge)) => pass.rerank(local, judge, recalled.clone()),
                        None => local,
                    })
                };
                // Without PostgreSQL the index lives in this process.
                let attach = |models: &RecallModels| {
                    let index = durable.as_ref()?;
                    let opened = rt.block_on(index.attach(&key.owner, models));
                    Some(opened.map(|(view, models)| (index, view, models)))
                };
                let remote = match &self.models {
                    Some(_) => None,
                    None => rt.block_on(crate::opengateway::chosen(
                        durable.as_deref(),
                        &key.owner,
                        lanes.clone(),
                    )),
                };
                let chosen = remote.is_some();
                let mut models = match &self.models {
                    // The host does not say over which connection they answer.
                    Some(models) => watched(models.clone(), None, None),
                    None => own(remote)?,
                };
                let mut kept = attach(&models);
                if chosen && matches!(kept, Some(Err(crate::recall::IN_USE))) {
                    // An open session still uses the local model. Join its index
                    // instead of sending every memory for one of our own.
                    let local = own(None)?;
                    if let Some(Ok(joined)) = attach(&local) {
                        kept = Some(Ok(joined));
                    }
                }
                let kept = kept.and_then(|kept| {
                    let cause = kept.as_ref().err().copied();
                    if let Some(cause) = cause {
                        eprintln!("psyche: {cause}. This session builds its own in memory");
                    }
                    let (index, view, settled) = kept.ok()?;
                    models = settled;
                    Some((index, view))
                });
                let view: Arc<dyn View> = match &kept {
                    Some((_, view)) => view.clone(),
                    None => Arc::new(MemoryView::default()),
                };
                let mut engine = memory_engine(
                    seat.clone(),
                    past.clone(),
                    view,
                    tiers.profile(CallKind::Extract).model,
                )
                .with_extract_sources(extract_sources)
                .with_workspace(workspace)
                .with_pause(crate::hygiene::PAUSE_MS, {
                    // Whoever waits for the engines gets every memory now.
                    let (talks, waits) = (db.clone(), !options.wait_engines);
                    move |owner, session| {
                        let key = SessionKey {
                            owner: owner.clone(),
                            name: session.into(),
                        };
                        waits && talks.held(&key).unwrap_or_default()
                    }
                });
                if let Some(name) = called {
                    engine = engine.with_person_label(key.owner.clone(), name);
                }
                if let Some(rules) = adaptation.clone() {
                    // A rule that the person took back stays out of recall.
                    engine = engine.with_withdrawn(move |line| rules.withdrew(line));
                }
                if let Some(index) = &durable {
                    let upkeep = Arc::new(crate::hygiene::Hygiene::new(
                        index.memories(),
                        seat.clone(),
                        past.clone(),
                        key.owner.clone(),
                    ));
                    // Store what the last conversation left before anything
                    // is archived or this one writes.
                    let opened = upkeep.open(Wall.now());
                    rt.block_on(crate::seat::announced(opened))
                        .map_err(|cause| {
                            let cause = format!(
                                "cannot bring the memories up to date ({}). None was lost. Try again",
                                cause.0
                            );
                            Failure(Exit::Session, cause)
                        })?;
                    engine = engine.with_usage(upkeep.clone());
                    hygiene = Some(upkeep);
                }
                if let Some(chars) = recall_chars {
                    engine = engine
                        .with_heard_chars(chars)
                        .with_recall_limits(chars, Default::default());
                }
                for call in tiers::MEMORY {
                    engine = engine.with_profile(call, tiers.profile(call));
                }
                if let Some(route) = &judgments {
                    engine = judgments::attach(route, engine);
                }
                let observed = match std::env::var_os("PSYCHE_PEER_POLICY") {
                    Some(raw) => {
                        let policy: PeerPolicy = serde_json::from_slice(raw.as_encoded_bytes())
                            .map_err(|_| {
                                Failure::new(Exit::Config, "invalid peer observation policy")
                            })?;
                        rt.block_on(policy.bind(&db, &key, seat.as_ref()))?
                    }
                    None => Dreamer::every(key.owner.clone()),
                };
                engine = engine.with_dreamer(observed);
                // Build the index, or add what a durable one lacks, before the
                // first lookup, whose time limit is for finding things. That
                // lookup reports a journal this step could not read.
                let _ = rt.block_on(async {
                    match &kept {
                        Some((index, view)) => index.follow(&engine, &db, &key.owner, view).await,
                        None => {
                            let cancel = Default::default();
                            engine.follow(&key.owner, &cancel).await.map(|_| ())
                        }
                    }
                });
                // Words are searchable now. Add vectors within a time limit.
                engine = models.attach(engine);
                if models.embed.is_some() || models.shadow.is_some() {
                    let limit = if options.wait_engines {
                        std::time::Duration::MAX
                    } else {
                        VECTORS_WITHIN
                    };
                    let done = rt.block_on(async {
                        let cancel = Default::default();
                        tokio::time::timeout(limit, engine.follow(&key.owner, &cancel)).await
                    });
                    if done.is_err() {
                        eprintln!(
                            "psyche: still indexing older memories by meaning. They can be found by words"
                        );
                    }
                }
                let talk = current::CurrentTalk {
                    engine: engine.clone(),
                    db: db.clone(),
                    seat: seat.clone(),
                };
                match adaptation.clone() {
                    Some(rules) => recalls(&mut plugs, &rules, &engine, talk),
                    None => {
                        plugs.opening.push(Box::new(engine.clone()));
                        plugs.shortening.push(Box::new(engine.clone()));
                        plugs.heard.push(Box::new(talk));
                    }
                }
                plugs.ended.push(Box::new(engine.clone()));
                mind = Some((engine, models));
            } else {
                let mut recall = psys_cognition::moirai::Recall::new(seat.clone())
                    .with_past(Arc::new(db.clone()))
                    .with_workspace(workspace);
                if let Some(rules) = adaptation.clone() {
                    recall = recall.with_withdrawn(move |line| rules.withdrew(line));
                }
                short_facts = Some(recall.clone());
                match adaptation.clone() {
                    Some(rules) => recalls(&mut plugs, &rules, &recall, recall.clone()),
                    None => {
                        plugs.opening.push(Box::new(recall.clone()));
                        plugs.shortening.push(Box::new(recall.clone()));
                        plugs.heard.push(Box::new(recall));
                    }
                }
            }
        }
        if moirai {
            psys_cognition::moirai::require(&mut plugs);
        }
        if let Some(talk) = village.talk {
            // Neither the day nor news from the village is raised while the
            // person works. A casual message brings what is missing. The plug
            // stays in a run that only works, which still needs its engine.
            plugs.heard.push(Box::new(psys_behavior::space::Offstage {
                plug: assembly::Within {
                    key: key.clone(),
                    plug: talk,
                },
                context: product.context(matches!(start, Start::Run(_))),
            }));
            crate::clotho::require(&mut plugs);
        }
        parts.world = village.worker.is_some() || attached.running > 0;
        // The check may show no more than the agent could read for itself.
        if checks
            && self.bridge_scope.is_none()
            && opening.grant.tools.iter().any(|tool| tool == "read")
        {
            use crate::project::{Project, told};
            let last = items.iter().rev().find_map(|item| match &item.event {
                Entry::Note(name, note) if told(name) => Some(note.text.clone()),
                _ => None,
            });
            let project = Project::new(key.clone(), Path::new(&opening.grant.folder), last);
            plugs.heard.push(Box::new(project.clone()));
            plugs.ended.push(Box::new(project));
        }
        parts.worker = worker_opening;
        parts.kit_workers = kit_workers;
        if let Some(behavior) = behavior {
            crate::pieria::register(&mut plugs, behavior, &mut folder.instructions);
        } else if kit.is_some() && !folder.instructions.fixed.is_empty() {
            folder.instructions.fixed.insert(0, '\n');
        }
        if let Some(kit) = kit {
            plugs.instructing.push(Box::new(kit));
        }
        if active && matches!(start, Start::Run(_)) && update.is_some() {
            let pending = std::sync::Mutex::new(update.take());
            plugs
                .heard
                .push(Box::new(assembly::RecoveredFolder(pending)));
        }
        if active && map_note.is_some() {
            let folder = std::sync::Mutex::new(Some(opening.grant.folder.clone().into()));
            plugs.heard.push(Box::new(crate::map::Recovered(folder)));
        }
        let guides = if resumed {
            Vec::new()
        } else {
            input::opening_notes(&folder.guides)
        };
        let plugs = assembly::assemble(plugs, folder.instructions, guides);
        parts.plugs = self
            .dispatcher(plugs)
            .map_err(|_| Failure::new(Exit::Config, "invalid plug registration"))?;
        if moirai {
            let engine = mind.as_ref().map(|(engine, _)| engine.clone());
            parts.plugs = parts.plugs.with_delivery_restore(move |key, recorded| {
                let notes: Vec<_> = recorded
                    .iter()
                    // Notes beside a summary have no name. Moirai knows its own.
                    .filter(|(name, _)| {
                        matches!(name.as_str(), "" | "moirai.opening" | "moirai.heard")
                    })
                    .map(|(_, note)| note.clone())
                    .collect();
                if let Some(engine) = &engine {
                    engine.restore(&key.owner, &key.name, &notes);
                } else if let Some(recall) = &short_facts {
                    recall.restore(&key.owner, &key.name, &notes);
                }
            });
        }
        let how = if resumed || matches!(start, Start::Resume) {
            How::Resume
        } else {
            How::Create
        };
        let recorded = if resumed {
            let entries = db.entries(&key).map_err(storage)?;
            exclusions.recall(&entries);
            Some(entries)
        } else {
            None
        };
        let (first, notice) = if let Start::Run(text) = start {
            let refused = |cause| Failure::new(Exit::Session, cause);
            // One command cannot ask back. Name the messages instead.
            let late = match &recorded {
                Some(entries) if !folder.files.pending() => {
                    exclusions.late(&text, entries).map_err(refused)?
                }
                _ => None,
            };
            let late = if let Some(late) = late {
                let notice = format!(
                    "{} Messages {:?} may hold the detail. Say 'Forget message N' to remove one.",
                    late.scope, late.matches
                );
                // Do not start or resume an answer with unguarded history.
                if !late.can_conceal {
                    return Err(Failure::new(Exit::NeedsAnswer, notice));
                }
                Some(notice)
            } else {
                None
            };
            let (text, notice) = exclusions
                .input(text, folder.files.attachment_instructions(), active)
                .map_err(refused)?;
            let notice = late.or_else(|| notice.map(str::to_owned));
            (Some((text, Delivery::Immediate)), notice)
        } else {
            (None, None)
        };
        let with_words = first.is_some();
        // A request to stop must cancel waiting contacts before anything runs.
        if let (Some(room), Some((text, _))) = (&contacts, &first)
            && rt.block_on(room.room.heard(text)).map_err(pieria_error)?
            && room.room.policy().check_ins()
        {
            eprintln!("psyche: waiting check-ins are cancelled. Use /contacts open to allow them");
        }
        let interrupted = if self.signals {
            Some(crate::signals::listen(&rt, events.clone())?)
        } else {
            None
        };
        if let Some(stop) = &interrupted {
            parts.opening_stop = stop.clone();
        }
        parts.opening_waits = Some(Arc::new(|| eprintln!("{}", crate::seat::WAITING)));
        let work_folder = opening.grant.folder.clone();
        let app = Icarus::new(parts);
        let models = crate::debug::Models {
            moirai: moirai.then(|| tiers.profile(CallKind::Extract).model),
            // The village comes first. Without one it is the space that watches the work.
            clotho: match (&village.worker, attached.watching.first()) {
                (Some((owner, _)), _) => Some((crate::debug::WORLD.into(), owner.clone())),
                (None, Some((space, owner, _))) => Some((space.engine(), owner.clone())),
                (None, None) => None,
            }
            .map(|(engine, owner)| crate::debug::Clotho {
                engine,
                owner,
                model: tiers.profile(CallKind::World).model,
            }),
            pieria: pieria.then_some(bench),
        };
        let mut background = psys_kit::background::Background::new(
            options.wait_engines,
            crate::seat::engines(),
            crate::report(),
        );
        background.wake = wake;
        background.outlive_outage = outlive_outage;
        background.model_advice = model_advice;
        let watch = Arc::new(crate::debug::Watch {
            activities: background.activities(),
            receipts: psys_runtime::drive::receipts::FileReceipts::at(dir),
            owner: key.owner.clone(),
            models,
            seat: seat.clone(),
            rules: adaptation.clone(),
            contacts: contacts.clone(),
            turns: Default::default(),
            memory: mind.as_ref().map(|(engine, _)| engine.clone()),
            last: Default::default(),
        });
        status.bind(crate::status::Sources {
            watch: watch.clone(),
            db: db.clone(),
            key: key.clone(),
            windows: windows.clone(),
        });
        let mut first = first;
        let mut notes = Vec::new();
        if let Some((name, text)) = mode_note {
            notes.push((name, text.to_owned()));
        }
        for skill in skills {
            notes.push(("skill", skill));
        }
        // The recorded tool descriptions stay fixed. Say when this invocation
        // has different access, unless an unfinished turn must go first.
        if !active && resumed && access_changed(&items, reach) {
            let (name, text) = access_note(reach);
            notes.push((name, text.to_owned()));
        }
        if !active && let Some(text) = map_note {
            notes.push((crate::map::NOTE, text));
        }
        // An unfinished turn goes on with what it knows. `/goal` tells it more.
        if !active && let Some(text) = goal_note {
            notes.push((crate::goals::NOTE, text));
        }
        // The files of this message are refused or saved by the open session.
        let attachments = if with_words {
            std::mem::take(&mut folder.attachments)
        } else {
            Vec::new()
        };
        let delayed =
            if !attachments.is_empty() || !active && (update.is_some() || !notes.is_empty()) {
                first.take()
            } else {
                None
            };
        let live = rt
            .block_on(
                app.open_with_health(key.clone(), opening, how, first, |health| {
                    if let Some(route) = &judgments {
                        route.bind(health);
                    }
                }),
            )
            .map_err(|e| runtime_failure(e, &hidden))?;
        if let Some(ending) = screens
            .browser
            .end(&background.wake, background.cancel.clone())
        {
            background.beside(rt.spawn(ending));
        }
        // One question does not wait for a mailbox. A conversation reads along.
        let collector = match &stores {
            Some(stores) if !working => crate::originals::Collector::new(&connected, stores, dir)?,
            _ => None,
        };
        if let Some(collector) = collector {
            let run = collector.run(&background.wake, background.cancel.clone());
            background.beside(rt.spawn(run));
        }
        if !bridged && outlive_outage {
            let run = scenarios.watch(postman.events.clone(), background.cancel.clone());
            background.beside(rt.spawn(run));
        }
        let erasing = seat.clone();
        background.live = Some(live.clone());
        // Revival has synchronized withdrawals with the store by this point.
        let requested = psys_kit::forget::Requested::at(dir, &key);
        let removal = if resumed {
            let entries = db.entries(&key).map_err(storage)?;
            let pending = requested.list().is_ok_and(|pending| !pending.is_empty());
            let erased = match &durable {
                // The last process may have ended between the seat and the index.
                Some(index) if pending => rt
                    .block_on(index.erase(&key.owner, seat.clone(), db.clone()))
                    .map_err(std::io::Error::other),
                _ => Ok(()),
            };
            let report = erased.and_then(|()| requested.reconcile(&key, &entries));
            report.unwrap_or_else(|_| {
                Some("Cannot read whether earlier removals are complete. Check /history.".into())
            })
        } else {
            None
        };
        let memories = mind.as_ref().map(|(engine, _)| {
            let owner = key.owner.clone();
            Arc::new(crate::clotho::Recollection::new(
                engine.clone(),
                owner,
                shift,
            ))
        });
        let beside = talk.clone();
        let behaving = engine.map(|engine| {
            Arc::new(crate::pieria::persona::Behaving {
                engine,
                mind: mind.as_ref().map(|(engine, _)| engine.clone()),
                talk,
                owner: key.owner.clone(),
                postman,
            })
        });
        let minds = mind.is_some();
        let mut streams = crate::corpus::Streams::new();
        for engine in [psys_corpus::seat::MEMORY, psys_corpus::seat::COMPLETION] {
            streams.insert(crate::corpus::stream(engine, &key.owner));
        }
        if let Some((engine, models)) = mind {
            let engine = models.stopping(engine, background.cancel.clone());
            let learned = originals.clone().filter(|_| learning).map(|originals| {
                let library =
                    crate::git::learned::Library::new(exclusions.clone(), product.members());
                let cancel = background.cancel.clone();
                let hearing = library.clone().hear(&background.wake, cancel);
                background.beside(rt.spawn(hearing));
                psys_cognition::mind::external::documents::Documents::new(
                    originals,
                    library,
                    crate::memory::workspace::SHARED.into(),
                    tiers.profile(CallKind::Extract),
                )
            });
            let arrivals = originals.iter().flat_map(|originals| {
                shelves.iter().map(|shelf| {
                    psys_cognition::mind::external::arrivals::Arrivals::new(
                        originals.clone(),
                        shelf.clone(),
                        crate::memory::workspace::SHARED.into(),
                        tiers.profile(CallKind::Extract),
                    )
                })
            });
            let engine = crate::hygiene::Tended::new(engine, past, hygiene)
                .with_talks(talks)
                .with_documents(learned)
                .with_arrivals(arrivals.collect());
            background.start(&rt, tiers.memory(), seat.clone(), key.owner.clone(), engine);
        } else if moirai {
            let memory =
                psys_cognition::moirai::Moirai::new(seat.clone(), String::new(), String::new())
                    .with_profile(tiers.drawing())
                    .with_past(Arc::new(db.clone()));
            background.start(&rt, tiers.memory(), seat.clone(), key.owner.clone(), memory);
        }
        if let Some((owner, engine)) = village.worker {
            use crate::clotho::{Engine, Shifted, space};
            let engine = engine
                .with_meetings(tiers.profile(CallKind::WorldMeeting))
                .with_memories(memories);
            // Its events are fiction, whatever a plan or a resident says.
            let attached = match engine {
                Engine::Planned(world) => {
                    kernel.attach(space(), village_on, owner, Shifted(*world, shift))
                }
                Engine::Living(world) => {
                    kernel.attach(space(), village_on, owner, Shifted(*world, shift))
                }
            };
            attached.map_err(|_| Failure::new(Exit::Session, Module::CRADLE.cause()))?;
        }
        let told = Arc::new(tokio::sync::Notify::new());
        let later = match attached.watching.is_empty() {
            true => None,
            false => {
                let books = (
                    tiers.meter.clone(),
                    tiers.receipts.clone(),
                    key.owner.clone(),
                );
                crate::clotho::later::plan(crate::cloud::services(), books, tiers.line.clone())?
            }
        };
        for (space, owner, landed) in attached.watching {
            use psys_world::space::{board::Reader, research::Research};
            let seat = seat.clone();
            let research = later.clone().map(|(provider, plan)| {
                Research::new(space.clone(), owner.clone(), seat.clone(), provider, plan)
            });
            let field = crate::clotho::field::Field {
                space: space.id().into(),
                reality: space.reality(),
                board: Reader::new(space, owner, seat.clone()),
                seat,
                memory: (originals.clone().filter(|_| minds))
                    .map(|originals| (originals, key.owner.clone())),
                notices: news.clone(),
                landed,
                told: told.clone(),
                research,
                done: Default::default(),
            };
            let (wakes, cancel) = (background.wake.subscribe(), background.cancel.clone());
            background.beside(rt.spawn(field.run(wakes, cancel)));
        }
        let mut rooms = vec![];
        if let Some(notices) = news.clone().filter(|_| !attached.ended.is_empty()) {
            let taken_back = crate::clotho::minutes::retract(notices, attached.ended);
            background.beside(rt.spawn(taken_back));
        }
        for (space, minutes, ended) in attached.meeting {
            let id = space.id().to_owned();
            rooms.push((id.clone(), minutes.clone()));
            let Some(notices) = news.clone() else {
                continue;
            };
            let rounds = crate::clotho::minutes::Rounds {
                space: id,
                minutes,
                notices,
                ended,
                told: told.clone(),
            };
            let (wakes, cancel) = (background.wake.subscribe(), background.cancel.clone());
            background.beside(rt.spawn(rounds.run(wakes, cancel)));
        }
        if let (Some(notices), Some(own)) = (news.clone(), &behaving) {
            let desk = crate::pieria::notices::Desk {
                notices,
                engine: own.engine.clone(),
                talk: beside.clone(),
                owner: key.owner.clone(),
                person: product.introduction(),
                profile: tiers.profile(CallKind::Reaction),
                host: tiers.beside_steps(&key.owner),
                events: events.clone(),
                told,
            };
            let (wakes, cancel) = (background.wake.subscribe(), background.cancel.clone());
            background.beside(rt.spawn(desk.run(wakes, cancel)));
        }
        let pictures = Arc::new(crate::declared::pictures::Pictures::new(&home));
        for space in kernel.running() {
            let owner = space.owner().clone();
            streams.insert(crate::corpus::stream(
                psys_outlets::run::Worker::name(&space),
                &owner,
            ));
            let of = space.space();
            let host = tiers.space(crate::clotho::rank(of), of.id(), pictures.clone(), &members);
            background.start(&rt, host, seat.clone(), owner, space);
        }
        if let Some(room) = behaving.as_ref().and_then(|own| own.engine.room.clone())
            && !check_ins.is_empty()
            // One command has no screen to say anything on afterwards.
            && outlive_outage
        {
            let rhythm = crate::declared::rhythm::Rhythm {
                check_ins,
                engine: behaving.as_ref().expect("has a room").engine.clone(),
                grounds: crate::declared::grounds::Grounds {
                    goals: goals.clone(),
                    room: room.clone(),
                    notices: news,
                    rooms,
                    reported: Default::default(),
                },
                room,
                talk: beside,
                seat: seat.clone(),
                owner: psys_types::Owner::new(key.owner.product(), key.owner.person(), "room")
                    .expect("fixed agent"),
                agent: product.behaves().agent().into(),
                person: product.introduction(),
                profile: tiers.profile(CallKind::Reaction),
            };
            let (wakes, cancel) = (background.wake.subscribe(), background.cancel.clone());
            let run = rhythm.run(seat.clone(), tiers.memory(), wakes, cancel);
            background.beside(rt.spawn(run));
        }
        if views.durable {
            let project = psys_kit::project::id(&work_folder);
            let owners = crate::views::owners(
                &key.owner,
                product.behaves().agent(),
                Some(&project),
                &watched,
            );
            let wakes = background.wake.subscribe();
            let cancel = background.cancel.clone();
            let keep = views.clone().keep(seat.clone(), owners, wakes, cancel);
            background.beside(rt.spawn(keep));
        }
        if let Some(collection) = collection {
            let project = psys_kit::project::id(&work_folder);
            let behaves = product.behaves();
            let room = psys_types::Owner::new(key.owner.product(), key.owner.person(), "room");
            let owners = crate::views::owners(&key.owner, behaves.agent(), Some(&project), &[]);
            let owners = owners.iter().chain(&room).chain([&key.owner]);
            let engine = psys_outlets::stream::LACHESIS;
            streams.extend(owners.map(|owner| crate::corpus::stream(engine, owner)));
            let source = crate::corpus::Source {
                sessions: db.clone(),
                current: key.clone(),
                ledger: seat.clone(),
                receipts: Arc::new(psys_runtime::drive::receipts::FileReceipts::at(dir)),
                dir: dir.into(),
                streams,
                signals: product.feedback().signals,
            };
            let (wakes, cancel) = (background.wake.subscribe(), background.cancel.clone());
            background.beside(rt.spawn(collection.keep(source, wakes, cancel)));
        }
        // A resumed run can be waiting for a worker to confirm recovery.
        if !active && let Some(note) = update.take() {
            rt.block_on(live.add_note("folder".into(), input::guide_note(note)))
                .map_err(|e| runtime_failure(e, &hidden))?;
        }
        for (name, text) in notes {
            let note = Note {
                text,
                from: vec![],
                seen: psys_types::Seen::ModelOnly,
            };
            rt.block_on(live.add_note(name.into(), note))
                .map_err(|e| runtime_failure(e, &hidden))?;
        }
        if let Some((words, delivery)) = delayed {
            rt.block_on(live.say_with(words, attachments, delivery, None))
                .map_err(|e| runtime_failure(e, &hidden))?;
        }
        if let Some(name) = options.name {
            db.set_title(&key, &name)?;
        }
        let titles = interactive.then(|| {
            let writers = tiers.titles(&key.owner, |model| calls.usual(model));
            let (here, events) = ((db.clone(), key.clone()), events.clone());
            titles::Titles::new(here, recorded.as_ref(), writers, events)
        });
        let workflow = self
            .bridge_scope
            .is_none()
            .then(|| crate::workflow::Workflow {
                plan: planning,
                folder: work_folder.into(),
                methods: product.methods(),
                goals,
            });
        let erase = durable.map(|index| (index, erasing));
        Bridge::new(
            rt,
            live,
            db,
            key,
            events,
            crate::bridge::Opened {
                resumed,
                first: with_words,
                background,
                advisor,
                noted,
                pending_folder: update,
                meter: tiers.meter.clone(),
                exclusions,
                notice,
                removal,
                adaptation,
                behaving,
                contacts,
                questions,
                off,
                workflow,
                screens,
                windows,
                switch: connections,
                via,
                watch,
                titles,
            },
            interrupted,
        )
        .map(|bridge| bridge.with_files(folder.files, requested, erase, folder.attachments))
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
