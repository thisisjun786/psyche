// SPDX-License-Identifier: AGPL-3.0-only
//! Assemble the installed command around one exclusive session writer.
use crate::cli::{Exit, Options, WorkMode};
use crate::hands::Reach;
use crate::models::RecallModels;
use crate::pieria::{Approvals, Product};
use crate::program::{Backend, Failure, Folder, Start};
use crate::{bridge::Bridge, config, hands, index, input, listing, session, subscription};
mod current;
#[cfg(any(test, feature = "evaluation-clock"))]
mod evaluation;
pub(crate) mod judgments;
mod routes;
pub(crate) mod switch;
mod tiers;
use crate::calls::Calls;
use psys_cognition::mind::{
    claim::Moment,
    engine::{
        Engine as Mind,
        peer::{Dreamer, Experience, Target},
    },
    ports::View,
    recall::MemoryView,
};
use psys_kit::assembly;
pub use psys_kit::judgments::JudgmentObserver;
use psys_model::{Clock, Gateway};
use psys_outlets::commit::Commit;
use psys_outlets::store::{Opened, StoreError, Writer};
use psys_outlets::{BoxFuture, Store};
use psys_record::{FileStore, Session, Sessions};
use psys_runtime::{How, Icarus, Module, Parts, host::dispatch::Dispatcher};
use psys_types::{
    At, CallKind, ChildGrant, Delivery, Entry, Item, Json, Lane, Limits, Note, Opening, RunId,
    SessionKey, SourceRef,
};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::{Arc, OnceLock, mpsc::SyncSender};
use std::time::{SystemTime, UNIX_EPOCH};
pub(crate) use tiers::budget_name;

// Policy comes from the trusted launcher, never model output or the work folder.
// Bind exact, original journal revisions. A missing or retired witness grants nothing.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PeerPolicy {
    owner: [String; 3],
    sessions: std::collections::BTreeMap<String, bool>,
    // Only a trusted host can opt a specific conversational prompt in.
    answers: std::collections::BTreeMap<String, Vec<String>>,
    reactions: Vec<String>,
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
    target: Target,
    world_record: Option<u64>,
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
        policy.sessions = self.sessions;
        for witness in self.experiences {
            if !policy.sessions.contains_key(&witness.session) {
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
                policy.witnessed((&source).into(), seq, row.proposal.at, what);
            }
            let event = Experience {
                id: witness.id,
                target: witness.target,
                reason,
            };
            if policy.experiences.insert((&source).into(), event).is_some() {
                return Err(invalid());
            }
        }
        Ok(policy)
    }
}

/// Core and the evaluation use the same Moirai configuration. Storing a
/// conversation asks the model only to extract statements. Repeated ones are
/// linked by code. A recall that shows two possible states of one thing has
/// that pair compared once, by the background worker.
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

fn switch(name: &str) -> Result<bool, Failure> {
    switch_or(name, false)
}

fn switch_or(name: &str, default: bool) -> Result<bool, Failure> {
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

// Only the parent display receives the optional aside. It never becomes a
// journal item, tool-capable request, permission argument or replay input.
struct AnswerDisplay {
    engine: Mind,
    host: Arc<psys_runtime::host::private::PrivateHost>,
    seat: Arc<dyn Commit>,
    db: Sessions,
    key: SessionKey,
    feelings: bool,
    prompts: Vec<String>,
    reactions: Vec<String>,
    exclusions: psys_kit::exclusions::Exclusions,
}

// Compare visible letters, ignoring case and punctuation. Treat a compound
// grapheme as a possible match for a single composed letter. A false match
// can only suppress the optional phrase.
fn quotes_impression(phrase: &str, impression: &str) -> bool {
    use unicode_segmentation::UnicodeSegmentation;
    if phrase.contains(impression) {
        return true;
    }
    let letters = |s: &str| {
        // Lowercase each scalar without word context, then expand uppercase
        // forms so both sharp S spellings and both sigmas compare alike.
        s.chars()
            .flat_map(char::to_lowercase)
            .flat_map(char::to_uppercase)
            .collect::<String>()
            .graphemes(true)
            .filter(|g| g.chars().any(char::is_alphanumeric))
            .map(|g| {
                let mut chars = g.chars();
                let first = chars.next();
                if chars.next().is_some() { None } else { first }
            })
            .collect::<Vec<_>>()
    };
    let needle = letters(impression);
    needle.is_empty()
        || letters(phrase).windows(needle.len()).any(|part| {
            part.iter()
                .zip(&needle)
                .all(|(a, b)| a.is_none() || b.is_none() || a == b)
        })
}

#[test]
fn display_rejects_repunctuated_and_decomposed_private_text() {
    let composed = "Enjoys caf\u{e9} tea.";
    let decomposed = "Enjoys cafe\u{301} tea!";
    assert!(quotes_impression(
        "enjoys tea with snacks!",
        "Enjoys tea with snacks."
    ));
    assert!(quotes_impression(composed, decomposed));
    assert!(quotes_impression(decomposed, composed));
    assert!(!quotes_impression("I might have a cup.", composed));
    // German sharp S has both a capital form and a two-letter expansion.
    let original = "Er mag s\u{fc}\u{df}en Tee.";
    for upper in ["ER MAG S\u{dc}\u{1e9e}EN TEE!", "ER MAG S\u{dc}SSEN TEE!"] {
        assert!(quotes_impression(upper, original));
        assert!(quotes_impression(original, upper));
    }
    // Greek final sigma has context-dependent lowercase forms.
    assert!(quotes_impression(
        "\u{039f}\u{03a3}.\u{039a}",
        "\u{039f}\u{03a3}."
    ));
    assert!(quotes_impression("\u{03bf}\u{03c2}", "\u{03bf}\u{03c3}"));
}

impl AnswerDisplay {
    fn question(&self, run: &str, seq: u64, answer: &str) -> Option<(String, SourceRef)> {
        let log = self.db.entries(&self.key).ok()?;
        let last = log.items.last()?;
        // A guarded Done carries the later release receipt sequence. Require
        // the latest visible end to match, including its released answer.
        if last.seq > seq
            || last.run.0.to_string() != run
            || !matches!(&last.event, Entry::Ended { why, answer: Some(text) } if why == "Answer" && text == answer)
        {
            return None;
        }
        let mut placed = None;
        for item in log.items.iter().filter(|i| i.run == last.run) {
            match &item.event {
                Entry::Placed(id) => placed = Some(id),
                Entry::Question { .. } | Entry::ChildStarted(_) | Entry::ToolResult { .. } => {
                    return None;
                }
                Entry::Answer { answer, .. }
                    if answer
                        .blocks
                        .iter()
                        .any(|b| matches!(b, psys_types::Block::Call { .. })) =>
                {
                    return None;
                }
                _ => {}
            }
        }
        let id = placed?;
        log.items.iter().find_map(|i| match &i.event {
            Entry::Words(m) if m.id == *id && !log.withdrawn.contains(&i.seq) => Some((
                m.text.clone(),
                psys_kit::evidence::source(&self.key, i, &log.origins),
            )),
            _ => None,
        })
    }

    async fn aside(&self, run: &str, seq: u64, answer: &str) -> Option<String> {
        use psys_outlets::run::{Host, PrivateEnd};
        if answer.trim().is_empty()
            || answer.contains("```")
            || serde_json::from_str::<serde_json::Value>(answer).is_ok()
        {
            return None;
        }
        use sha2::{Digest, Sha256};
        let (question, line) = self.question(run, seq, answer)?;
        let hash = base16ct::lower::encode_string(&Sha256::digest(question.as_bytes()));
        if !self.prompts.contains(&hash) || self.reactions.is_empty() {
            return None;
        }
        let owner = &self.key.owner;
        let at = Moment(Wall.now().0.try_into().ok()?);
        let select = || {
            self.engine
                .answer_cards(owner, &question, at, self.feelings)
        };
        // The background worker may still hold the one memory slot for this
        // turn. Retry only before dispatch, against a fresh source snapshot.
        let (cards, json) = loop {
            let cards = match select().await {
                Ok(cards) => cards?,
                Err(e) if e.0 == "peer sources changed" => {
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    continue;
                }
                Err(_) => return None,
            };
            let mut sources = cards.sources.clone();
            sources.push(line.clone());
            let request =
                self.engine
                    .private_answer(owner, &cards, &question, answer, &self.reactions);
            if request.input.len() > 32_768
                || self.exclusions.receipt(request.input.clone())? != request.input
                || self.question(run, seq, answer)? != (question.clone(), line.clone())
            {
                return None;
            }
            let host = self.host.guarded(self.seat.clone(), sources);
            match host.private(request, None, &Default::default()).await.end {
                PrivateEnd::Answer(json) => break (cards, json),
                PrivateEnd::BudgetDeferred(psys_types::BudgetStop::Busy) => {
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
                _ => return None,
            }
        };
        // Private model text never crosses the display boundary. Only a
        // one-based index into the host's public phrases is accepted.
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Choice {
            choice: usize,
        }
        let choice = serde_json::from_str::<Choice>(&json.0).ok()?.choice;
        let text = self.reactions.get(choice.checked_sub(1)?)?.trim();
        if text.is_empty()
            || cards
                .impressions()
                .any(|entry| quotes_impression(text, entry))
            || text.chars().any(char::is_control)
            || text.chars().count() > 160
            || select().await.ok()?? != cards
            || self.question(run, seq, answer)? != (question, line)
        {
            return None;
        }
        self.exclusions.receipt(format!(" {text}"))
    }

    fn connect(
        self,
        rt: &tokio::runtime::Runtime,
        events: SyncSender<session::Input>,
    ) -> Result<SyncSender<session::Input>, Failure> {
        use crate::{protocol::Event, session::Input};
        let (tx, rx) = std::sync::mpsc::sync_channel(16);
        let handle = rt.handle().clone();
        std::thread::Builder::new().spawn(move || {
            for mut message in rx {
                if let Input::Live(event) = &mut message
                    && let Event::Done { seq, run, answer } = &mut **event
                    && let Some(text) = handle.block_on(async {
                        tokio::time::timeout(
                            std::time::Duration::from_secs(8),
                            self.aside(run, *seq, answer),
                        )
                        .await
                        .ok()
                        .flatten()
                    })
                {
                    // The durable answer and machine-readable result stay byte-identical.
                    if events
                        .send(Input::live(Event::Text {
                            run: run.clone(),
                            text,
                        }))
                        .is_err()
                    {
                        break;
                    }
                }
                if events.send(message).is_err() {
                    break;
                }
            }
        })?;
        Ok(tx)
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
        let entries = Sessions::at(dir).current(&key).ok()?;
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
        At(SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64)
    }
}

// Reading the opening and passing the same descriptor to Icarus keeps the
// exclusive lock across selection, validation and revival.
#[derive(Clone)]
struct Locked {
    file: Arc<FileStore>,
    files: psys_kit::forget::Files,
    // Stored on the opening envelope. Markdown within either part is arbitrary.
    addition_bytes: Option<usize>,
    /// The route of the model, stored on the envelope of each choice.
    via: switch::Via,
    /// Set for a child session, which stays on the route it began on.
    child: Option<Arc<switch::Switch>>,
}

impl Locked {
    fn new(file: FileStore, files: psys_kit::forget::Files) -> Self {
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
mod steps;
pub mod world;

struct JournalTalks {
    db: Sessions,
    key: SessionKey,
    writer: std::sync::Weak<FileStore>,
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

fn load_village(
    talks: JournalTalks,
    seat: Arc<dyn Commit>,
    profile: psys_types::CallProfile,
    shift: crate::clotho::Shift,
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
            true,
            &home,
            &owner,
            seat.clone(),
            &profile,
            Some(talks.clone()),
            shift,
        )?;
        let talk = if matches!(engine, Some((_, Engine::Living(_)))) {
            Talk::new(&home, &owner, seat, &profile, talks)?.map(|talk| talk.shifted(shift))
        } else {
            None
        };
        Ok::<_, &'static str>(Village {
            worker: engine,
            talk,
        })
    };
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    let start = std::thread::Builder::new().spawn(move || {
        let _ = send.send(load());
    });
    let result = start.map_err(|_| "cannot start Clotho").and_then(|_| {
        receive
            .recv_timeout(std::time::Duration::from_millis(Opening::LIMIT_MS))
            .map_err(|_| "Clotho did not start in time")?
    });
    result.map_err(|_| Failure::new(Exit::Session, Module::CRADLE.cause()))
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
        (None, None) => (product.agent.effort.clone().unwrap_or_default(), None),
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
            limits: Limits {
                turns: 128,
                retries: 3,
                deaths: 3,
                all_deaths: 10,
                ms: 300_000,
            },
        },
        tools,
        shape: None,
        parent: None,
    })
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
        let world_owner = crate::clotho::owner(owner);
        if &world_owner != owner {
            let world = files.read(&world_owner)?;
            report.attempts.extend(world.attempts);
            report.damaged += world.damaged;
        }
        Ok(report)
    }
    fn fork(&self, dir: &Path, from: &str, to: &str) -> Result<(), Failure> {
        index::fork(&self.product()?.owner, dir, from, to)
    }
    fn forget(
        &self,
        dir: &Path,
        name: Option<&str>,
        text: &str,
    ) -> Result<crate::protocol::Event, Failure> {
        use crate::protocol::Event;
        use psys_kit::forget::{Requests, Resolution};
        let ask = || Event::ForgetQuestion {
            id: 1,
            matches: vec![],
            proposed: None,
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
        let crate::seat::Selected { seat, index, .. } = selected;
        let requested = psys_kit::forget::Requested::at(dir, &key);
        let connected = crate::seat::connected(dir);
        let db = Sessions::at(dir);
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
        let withdraw = |session: &mut Session<FileStore>, seq| {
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
            if result.is_ok() && requested.verified(seq).is_err() {
                eprintln!("psyche: The removal is complete, but its progress note remains.");
            }
            crate::forget::receipt(1, seq, result, connected)
        };
        let items = session.items().map_err(storage)?;
        // An interrupted sweep has already hidden the line from normal
        // selection. Only the exact number and its own durable marker can
        // authorize retrying that same withdrawal.
        if let Some(psys_kit::forget::Target::Sequence(seq)) = psys_kit::forget::parse(text)
            && let Some(item) = items
                .iter()
                .find(|i| i.seq == seq && matches!(i.event, Entry::Words(_)))
        {
            let source = session.line_source(item, 0);
            if items
                .iter()
                .any(|i| matches!(&i.event, Entry::Withdrawn { source: s } if *s == source))
            {
                return Ok(withdraw(&mut session, seq));
            }
        }
        let mut requests = Requests::default();
        requests.files.restore(session.read()).map_err(storage)?;
        match requests
            .resolve(text, &key, || Ok(db.entries(&key)?))
            .map_err(|_| Failure::new(Exit::Session, "Cannot verify the requested message."))?
        {
            Resolution::Ask { matches, proposed } => Ok(Event::ForgetQuestion {
                id: 1,
                matches,
                proposed,
            }),
            Resolution::Withdraw(seq) => Ok(withdraw(&mut session, seq)),
            _ => Ok(ask()),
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
        let engines = config::engines(options.engines.as_deref())
            .map_err(|e| Failure::new(Exit::Config, e))?;
        // A village that is off leaves no word in anything the model or the person is shown.
        let village_on = product.world && engines.iter().any(|name| name == "clotho");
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
        let db = Sessions::at(dir);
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
        let switches = crate::pieria::Switches::from_env()?;
        let off = switches.off(pieria);
        if !pieria && !switches.named().is_empty() {
            eprintln!(
                "psyche: {} has no effect without the pieria engine. Add pieria to --engines or PSYCHE_ENGINES",
                switches.named().join(", ")
            );
        }
        let moirai = engines.iter().any(|name| name == "moirai");
        // A bridge host grants its own fixed tools and never the whole account.
        let bridged = self.bridge_scope.is_some();
        let unconfined = folder.unconfined;
        let reach = |approvals| match approvals {
            _ if bridged => Reach::Confined,
            _ if unconfined => Reach::Full,
            Approvals::Workspace => Reach::Workspace,
            Approvals::Every => Reach::Confined,
        };
        let contexts = crate::contexts::Contexts::new(&product.agent)?;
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
            let reach = reach(product.approvals_for(items));
            let mut tools = reach.tools();
            if moirai {
                tools.extend(crate::memory::tools());
            }
            tools.push(crate::status::tool());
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
        let approvals = product.approvals_for(&items);
        let reach = reach(approvals);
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
            psys_record::publication::Publication::pending(journal.read(), item.run)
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
        let mode = options.mode.or_else(|| {
            items.iter().rev().find_map(|item| match &item.event {
                Entry::Note(name, _) if name == "mode-plan" => Some(WorkMode::Plan),
                Entry::Note(name, _) if name == "mode-default" => Some(WorkMode::Default),
                _ => None,
            })
        });
        let plan = mode == Some(WorkMode::Plan);
        let planning = psys_kit::hands::PlanMode::new(plan);
        let allowed = contexts.allowed(&product.agent);
        let unattended_shell = !plan
            && matches!(start, Start::Run(_))
            && (reach == Reach::Workspace
                || folder
                    .child_allow
                    .iter()
                    .any(|n| n == "all" || n == "shell"));
        let gate = match &self.bridge_scope {
            Some(scope) => scope.gate(&key, plan, allowed),
            None => hands::external_gate(
                key.clone(),
                std::mem::take(&mut folder.child_allow),
                planning.clone(),
                allowed,
                match approvals {
                    Approvals::Every => None,
                    Approvals::Workspace => {
                        // Memory takes only the person's exact words of this
                        // turn and keeps them here, so it needs no question.
                        let folder = Path::new(&opening.grant.folder);
                        Some(hands::Workspace::at(folder)?.with_local(&crate::memory::TOOLS))
                    }
                },
                external.read_only(),
            ),
        };
        let affinity = Sha256::new()
            .chain_update(dir.canonicalize()?.as_os_str().as_encoded_bytes())
            .chain_update([0])
            .chain_update(opening.affinity.name.as_bytes())
            .finalize();
        let affinity = base16ct::lower::encode_string(&affinity);
        let windows = windows.through(routes.chat.as_ref());
        let tiers = Arc::new(tiers::Tiers::open(dir, &key, routes, &affinity)?);
        let judgments = dedicated.map(|gateway| {
            Arc::new(judgments::route(
                gateway,
                &key,
                &tiers,
                self.judgments.clone(),
                seat.clone(),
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
            )?
        } else {
            Village::default()
        };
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
        // It also has no later request that a prepared summary could serve.
        parts.early_summary = outlive_outage;
        parts.relevance = crate::stencil::pass().and_then(crate::stencil::Pass::relevance);
        parts.outline = Some(Arc::new(psys_kit::outline::Folded(parts.relevance.clone())));
        parts.private_model = Some(tiers.periodic());
        if pieria {
            parts.selector = Some(Arc::new(crate::pieria::evidence::Selection {
                key: key.clone(),
                windows: windows.clone(),
            }));
        }
        parts.context_window = windows.setting;
        let worker = hands::hands(key.clone(), &opening.grant.folder, dir, reach)?;
        parts.child_hands = Some(hands::children(&opening.grant, dir, reach)?);
        parts.child_tools = hands::worker_tool;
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
        let worker = psys_kit::actions::wrap(
            worker,
            db.clone(),
            key.clone(),
            Arc::new(crate::memory::Memory {
                seat: seat.clone(),
                enabled: moirai,
            }),
        );
        let hands = list.wrap(psys_kit::look_back::wrap(worker, db.clone(), key.clone()));
        // The engines start later. The tool finds them once they have.
        let status = Arc::new(crate::status::Status::default());
        let hands = contexts.wrap(crate::status::wrap(hands, status.clone()));
        let hands = psys_kit::provider_auth::wrap(
            hands,
            db.clone(),
            key.clone(),
            Arc::new(crate::provider_auth::Accounts::new({
                let connections = connections.clone();
                Arc::new(move || connections.now().provider())
            })),
        );
        // A saved session's programs start in the folder it recorded.
        let external = if opening.grant.folder == folder.path {
            external
        } else {
            connect(&opening.grant.folder)?
        };
        if !bridged {
            external.serve_programs(&mut parts);
        }
        parts.hands = Some(external.wrap(hands, key.clone()));
        let pieria_error = |cause: &str| Failure::new(Exit::Session, cause);
        let (judge, pass_judge) = judgments::judge(
            judgments.clone(),
            (&tiers, &opening),
            seat.clone(),
            key.owner.clone(),
        );
        let judges: Arc<dyn psys_behavior::host::Judges> =
            Arc::new(crate::pieria::host::Bench(judge.clone()));
        let desk: Arc<dyn psys_behavior::host::Host> =
            Arc::new(crate::pieria::host::Desk(exclusions.clone()));
        let talk: Arc<dyn psys_behavior::host::Conversation> =
            Arc::new(crate::pieria::host::Talk {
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
        let adaptation = match switches.adaptation {
            Some(repetitions) if pieria => {
                let rules = Arc::new(psys_behavior::habits::Habits::new(
                    rows.clone(),
                    desk.clone(),
                    talk.clone(),
                    judges.clone(),
                    key.clone(),
                    repetitions,
                ));
                rt.block_on(crate::seat::announced(rules.open()))
                    .map_err(pieria_error)?;
                plugs
                    .heard
                    .push(Box::new(psys_behavior::habits::Corrections(rules.clone())));
                Some(rules)
            }
            _ => None,
        };
        let contacts = match switches.contacts {
            Some(policy) if pieria => {
                let folder = Path::new(&opening.grant.folder).canonicalize()?;
                let may_read = opening.grant.tools.iter().any(|tool| tool == "read");
                let room = Arc::new(psys_behavior::contacts::Room::new(
                    rows,
                    desk,
                    talk,
                    judges,
                    key.clone(),
                    policy,
                ));
                rt.block_on(crate::seat::announced(room.open()))
                    .map_err(pieria_error)?;
                plugs
                    .heard
                    .push(Box::new(psys_behavior::contacts::Commitments(room.clone())));
                Some(Arc::new(crate::pieria::contacts::Contacts {
                    room,
                    agent: key.owner.clone(),
                    folder,
                    may_read,
                    exclusions: exclusions.clone(),
                }))
            }
            _ => None,
        };
        let mut mind = None;
        let past: Arc<dyn psys_outlets::past::Past> = Arc::new(db.clone());
        let mut hygiene = None;
        let mut short_facts = None;
        let mut display = None;
        if moirai {
            rt.block_on(crate::seat::announced(seat.start("moirai")))
                .map_err(|_| Failure::new(Exit::Session, Module::Mnemosyne.cause()))?;
            // The folder this session recorded, not the one it is resumed from.
            let workspace = crate::memory::workspace::scope(&db, &opening.grant.folder)
                .ok_or_else(|| Failure::new(Exit::Session, "session has no folder"))?;
            if switch_or("PSYCHE_MIND", true)? {
                let own = |remote| {
                    // A typed judge takes the place of the local one.
                    let local = RecallModels::local(judgments.is_none(), remote)?;
                    Ok::<_, Failure>(match crate::stencil::pass().zip(pass_judge.clone()) {
                        Some((pass, judge)) => pass.rerank(local, judge),
                        None => local,
                    })
                };
                // Without PostgreSQL the index lives in this process.
                let attach = |models: &RecallModels| {
                    let index = durable.as_ref()?;
                    let view = rt.block_on(index.attach(&key.owner, models.embed.as_deref()));
                    Some(view.map(|view| (index, view)))
                };
                let remote = match &self.models {
                    Some(_) => None,
                    None => rt.block_on(crate::opengateway::chosen(durable.as_deref(), &key.owner)),
                };
                let chosen = remote.is_some();
                let mut models = match &self.models {
                    Some(models) => models.clone(),
                    None => own(remote)?,
                };
                let mut kept = attach(&models);
                if chosen && matches!(kept, Some(Err(crate::recall::IN_USE))) {
                    // An open session still uses the local model. Join its index
                    // instead of sending every memory for one of our own.
                    let local = own(None)?;
                    if let Some(Ok(joined)) = attach(&local) {
                        (models, kept) = (local, Some(Ok(joined)));
                    }
                }
                let kept = kept.and_then(|kept| {
                    let cause = kept.as_ref().err().copied();
                    if let Some(cause) = cause {
                        eprintln!("psyche: {cause}. This session builds its own in memory");
                    }
                    kept.ok()
                });
                let view: Arc<dyn View> = match &kept {
                    Some((_, view)) => view.clone(),
                    None => Arc::new(MemoryView::default()),
                };
                let mut engine = memory_engine(
                    seat.clone(),
                    Arc::new(db.clone()),
                    view,
                    tiers.profile(CallKind::Extract).model,
                )
                .with_extract_sources(extract_sources)
                .with_workspace(workspace);
                if let Some(rules) = adaptation.clone() {
                    // Pieria gives the requests it keeps beside each message.
                    // Twice in one request would only repeat them.
                    engine = engine.with_host_rules_for(move |line| rules.keeps(line));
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
                engine = engine.with_heard_chars(recall_chars.unwrap_or(config::HEARD_CHARS));
                if let Some(chars) = recall_chars {
                    engine = engine.with_recall_limits(chars, Default::default());
                }
                for call in tiers::MEMORY {
                    engine = engine.with_profile(call, tiers.profile(call));
                }
                if let Some(route) = &judgments {
                    engine = judgments::attach(route, engine);
                }
                if let Some(raw) = std::env::var_os("PSYCHE_PEER_POLICY") {
                    let mut policy: PeerPolicy = serde_json::from_slice(raw.as_encoded_bytes())
                        .map_err(|_| {
                            Failure::new(Exit::Config, "invalid peer observation policy")
                        })?;
                    let prompts = policy.answers.remove(&key.name);
                    let reactions = std::mem::take(&mut policy.reactions);
                    // A launcher can narrow the product's declaration, never widen it.
                    let feelings = switch("PSYCHE_PEER_FEELINGS")? && product.feelings;
                    let mut policy = rt.block_on(policy.bind(&db, &key, seat.as_ref()))?;
                    policy.feelings = feelings;
                    engine = engine.with_dreamer(policy);
                    if let Some(prompts) = prompts {
                        display = Some(AnswerDisplay {
                            engine: engine.clone(),
                            host: tiers.memory(),
                            seat: seat.clone(),
                            db: db.clone(),
                            key: key.clone(),
                            exclusions: exclusions.clone(),
                            feelings,
                            reactions,
                            prompts,
                        });
                    }
                }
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
                if models.embed.is_some() {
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
                plugs.opening.push(Box::new(engine.clone()));
                plugs.shortening.push(Box::new(engine.clone()));
                plugs.heard.push(Box::new(current::CurrentTalk {
                    engine: engine.clone(),
                    db: db.clone(),
                    seat: seat.clone(),
                }));
                plugs.ended.push(Box::new(engine.clone()));
                mind = Some((engine, models));
            } else {
                let recall =
                    psys_cognition::moirai::Recall::new(seat.clone()).with_workspace(workspace);
                short_facts = Some(recall.clone());
                plugs.opening.push(Box::new(recall.clone()));
                plugs.shortening.push(Box::new(recall.clone()));
                plugs.heard.push(Box::new(recall));
            }
        }
        if moirai {
            psys_cognition::moirai::require(&mut plugs);
        }
        if let Some(talk) = village.talk {
            if !resumed {
                plugs.opening.push(Box::new(talk.clone()));
            }
            plugs.shortening.push(Box::new(talk.clone()));
            plugs.heard.push(Box::new(assembly::Within {
                key: key.clone(),
                plug: talk,
            }));
            crate::clotho::require(&mut plugs);
        }
        parts.world = village.worker.is_some();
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
            clotho: (village.worker.is_some()).then(|| tiers.profile(CallKind::World).model),
            pieria,
        };
        let mut background = psys_kit::background::Background::new(
            options.wait_engines,
            crate::seat::engines(),
            crate::report(),
        );
        background.window_seconds = tiers.budget.window_seconds();
        background.outlive_outage = outlive_outage;
        let watch = Arc::new(crate::debug::Watch {
            activities: background.activities(),
            receipts: psys_runtime::drive::receipts::FileReceipts::at(dir),
            owner: key.owner.clone(),
            models,
            seat: seat.clone(),
            rules: adaptation.clone(),
            contacts: contacts.clone(),
            turns: Default::default(),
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
        if let Some((engine, models)) = mind {
            let engine = models.stopping(engine, background.cancel.clone());
            let engine = crate::hygiene::Tended::new(engine, past, hygiene, Wall.now());
            background.start(&rt, tiers.memory(), seat.clone(), key.owner.clone(), engine);
        } else if moirai {
            let memory =
                psys_cognition::moirai::Moirai::new(seat.clone(), String::new(), String::new())
                    .with_profile(tiers.drawing())
                    .with_past(Arc::new(db.clone()));
            background.start(&rt, tiers.memory(), seat.clone(), key.owner.clone(), memory);
        }
        let mut kernel = psys_world::space::Kernel::default();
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
        for space in kernel.running() {
            let owner = space.owner().clone();
            background.start(&rt, tiers.world(), seat.clone(), owner, space);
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
            rt.block_on(live.say_with(words, attachments, delivery))
                .map_err(|e| runtime_failure(e, &hidden))?;
        }
        if let Some(name) = options.name {
            db.set_title(&key, &name)?;
        }
        let events = match display {
            Some(display) => display.connect(&rt, events)?,
            None => events,
        };
        let workflow = self
            .bridge_scope
            .is_none()
            .then(|| crate::workflow::Workflow {
                plan: planning,
                folder: work_folder.into(),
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
                pending_folder: update,
                budget: tiers.budget.clone(),
                exclusions,
                notice,
                removal,
                adaptation,
                contacts,
                questions,
                off,
                workflow,
                windows,
                switch: connections,
                via,
                watch,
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
