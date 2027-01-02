// SPDX-License-Identifier: AGPL-3.0-only
//! One conversation on Telegram. It decides without waiting for the network
//! or the model, so /stop and /new always work.
use super::{
    Gateway,
    api::File,
    core::{Core, End, Launch, Life},
    files,
    outbox::{self, Out, Question},
    route::{Command, Scope, Voice, help},
    state::Route,
    text,
};
use crate::{
    lines,
    listing::{self, Row},
    live::App,
    program::{Backend as _, Failure},
    protocol::{
        Event, Outcome, QuestionReason, Request, Speaker, When, WorkMode, file_edit_preview,
    },
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::Arc,
};
use tokio::{
    sync::{
        mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
        oneshot,
    },
    task::JoinHandle,
    time::Instant,
};

const SILENT: &str = "No speech service is set up on this computer, so answers come as text.";
const LISTED: usize = 10;
/// Tool lines and characters in the progress message.
const STEPS: usize = 6;
const PARTIAL: usize = 1500;
/// An action longer than this is sent as a file with the start as a preview.
const ACTION: usize = 3000;
const PREVIEW: usize = 1200;

pub enum Inbound {
    /// With who wrote it, in a chat of several people.
    Text(Command, Option<Speaker>),
    File(Sent),
    /// A picture of a kind that only Telegram shows.
    Sticker,
    /// A report is about to reach this chat. What comes after it may answer it, so
    /// that waits until the report is recorded.
    Hold(oneshot::Receiver<Vec<Job>>),
    /// Promised work is due in this chat, and its session starts it once it is open.
    Open,
    Press {
        id: String,
        token: String,
        allow: bool,
    },
}

/// A message with a file.
#[derive(Debug)]
pub struct Sent {
    pub file: File,
    /// The words that came with it.
    pub text: String,
    /// The pictures of one album arrive as separate messages.
    pub album: Option<String>,
    /// In a group only one picture of an album names the bot.
    pub addressed: bool,
    /// Spoken into Telegram, unlike a sound file.
    pub voice: bool,
    /// Who sent it, in a chat of several people.
    pub speaker: Option<Speaker>,
}

pub enum Job {
    /// Goes to the model now, or after the current work.
    Say(String, When),
    /// The words of a voice message. They become [`Self::Say`] once they are here.
    Heard(String, When),
    /// A message sent while nothing ran. It may open a door without a slash.
    Fresh(String),
    /// A message whose answer someone wants to hear.
    Aloud(String),
    Line(String),
    /// A message with files. They are deleted with the folder once Core has them.
    Files {
        text: String,
        when: When,
        files: Vec<PathBuf>,
        _folder: Arc<tempfile::TempDir>,
    },
    /// Nothing behind this is sent before the jobs that take its place are here.
    Wait {
        jobs: oneshot::Receiver<Vec<Job>>,
        /// They will give the model work.
        works: bool,
    },
    /// Ask a reopened session whether it still works on something.
    Refresh,
}

/// An update waiting for Core has not started. Keep its number until dispatch,
/// and who wrote it.
type Queued = (Option<i64>, Option<Speaker>, Job);

/// The jobs that take the place of the first one, once they are here.
async fn arrived(jobs: &mut VecDeque<Queued>) -> Vec<Job> {
    match jobs.front_mut().map(|(_, _, job)| job) {
        Some(Job::Wait { jobs, .. }) => jobs.await.unwrap_or_default(),
        _ => std::future::pending().await,
    }
}

impl Job {
    /// Whether it gives the model work, unlike a setting or a list.
    fn works(&self) -> bool {
        let door = match self {
            Self::Say(..) | Self::Heard(..) | Self::Aloud(_) | Self::Files { .. } => return true,
            Self::Wait { works, .. } => return *works,
            Self::Refresh => return false,
            Self::Fresh(text) => match lines::slashless(text, 1) {
                None => return true,
                door => door,
            },
            Self::Line(line) => lines::door(line, 1),
        };
        matches!(door, Some(Request::UseSkill { text: Some(_), .. }))
    }
}

/// A job that Core has not answered yet, with the run it was meant for.
struct Asked {
    update: Option<i64>,
    speaker: Option<Speaker>,
    id: u64,
    job: Job,
    run: Option<String>,
}

/// An open question. Its button names only the token.
struct Ask {
    run: String,
    act: u64,
    revision: u64,
    permission: String,
    sent: Option<(u64, bool)>,
}

struct Step {
    call: String,
    tool: String,
    /// What it works on, if core named it.
    about: Option<String>,
    outcome: Option<Outcome>,
}

/// A message that Core took, with its run.
struct Wish {
    run: String,
    message: String,
}

impl Wish {
    /// Whether an answer of `run` is the one to this message. `before` names the
    /// message that the run read only after that answer.
    fn answered_by(&self, run: &str, before: Option<&str>) -> bool {
        let number = |message: &str| message.parse::<u64>().ok();
        self.run == run && before.is_none_or(|before| number(before) > number(&self.message))
    }
}

/// Whether someone wished to hear this answer. Wishes for later ones stay.
fn wished(wishes: &mut Vec<Wish>, run: &str, before: Option<&str>) -> bool {
    let open = wishes.len();
    wishes.retain(|wish| !wish.answered_by(run, before));
    wishes.len() < open
}

/// What belongs to one process of the core. A new generation starts empty.
#[derive(Default)]
struct Live {
    core: Option<Core>,
    ready: bool,
    run: Option<String>,
    sent: Option<Asked>,
    stopping: Option<u64>,
    /// The last request to stop, also after its run ended.
    stop: Option<u64>,
    asks: HashMap<String, Ask>,
    steps: VecDeque<Step>,
    /// The latest words of the model beside its tools.
    partial: String,
    retrying: Option<String>,
    /// The messages whose answers are said aloud, whatever the chat is set to.
    aloud: Vec<Wish>,
    /// Commands that go on in the background. They end with the process.
    tasks: HashSet<String>,
}

pub struct Worker {
    gateway: Arc<Gateway>,
    scope: Scope,
    inbound: UnboundedReceiver<(Option<i64>, Inbound)>,
    out: UnboundedSender<Out>,
    lives: UnboundedSender<(u64, Life)>,
    generation: u64,
    next: u64,
    jobs: VecDeque<Queued>,
    /// Wait for the next disk attempt without blocking Core events or /stop.
    retry: Option<Instant>,
    deferred: VecDeque<(Option<i64>, Inbound)>,
    /// Stops already acted on. Retry only their inbox write.
    cancelled: Vec<i64>,
    live: Live,
    /// Processes that are still ending, by session.
    ending: Vec<(String, JoinHandle<()>)>,
    model: Option<(String, Option<String>)>,
    planning: bool,
    /// The album that is arriving, and where its next pictures go.
    album: Option<(String, UnboundedSender<Sent>)>,
    /// Pictures of a group album whose words have not named the bot yet.
    early: Vec<Sent>,
    used: Instant,
    /// The chat knows that its session does not open. Promised work tries it
    /// again every minute, and only a message of a person gets another answer.
    shut: bool,
}

/// Serve one conversation until the gateway closes `inbound`.
pub async fn run(
    gateway: Arc<Gateway>,
    scope: Scope,
    inbound: UnboundedReceiver<(Option<i64>, Inbound)>,
) {
    let (out, queue) = unbounded_channel();
    let sender = tokio::spawn(outbox::run(gateway.clone(), scope, queue));
    let (lives, mut events) = unbounded_channel();
    let mut worker = Worker::new(gateway, scope, inbound, out, lives);
    worker.serve(&mut events).await;
    if worker.live.run.is_some() {
        worker.say("The gateway stopped, and this work with it. Send a message once it is back.");
    }
    worker.leave(End::Now, "The gateway stopped");
    for (_, core) in std::mem::take(&mut worker.ending) {
        let _ = core.await;
    }
    drop(worker);
    let _ = tokio::time::timeout(super::FLUSH, sender).await;
}

/// The session of a chat, assigned on first use, and whether that was saved.
pub fn route(gateway: &Gateway, scope: Scope) -> (Route, std::io::Result<()>) {
    let mut state = gateway.state();
    if let Some(route) = state.route(&scope.key()) {
        return (route, Ok(()));
    }
    let route = fresh(gateway, scope);
    let saved = state.set_route(scope.key(), route.clone());
    (route, saved)
}

fn fresh(gateway: &Gateway, scope: Scope) -> Route {
    Route {
        session: fresh_id(scope),
        folder: gateway.folder.clone(),
    }
}

/// A session ID that no other chat uses.
fn fresh_id(scope: Scope) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let seed = format!("{} {now:?} {}", scope.key(), std::process::id());
    format!("tg-{}-{}", now.as_secs(), short_hash(&seed))
}

fn short_hash(text: &str) -> String {
    base16ct::lower::encode_string(&Sha256::digest(text.as_bytes())[..8])
}

fn title(row: &Row) -> &str {
    let name = row.title.as_deref().or(row.about.as_deref());
    name.filter(|name| !name.is_empty())
        .unwrap_or("no words yet")
}

async fn sessions(folder: PathBuf) -> Result<Vec<Row>, String> {
    tokio::task::spawn_blocking(move || App::command().list(&folder))
        .await
        .map_err(|_| "Cannot list the sessions.".to_owned())?
        .map_err(|Failure(_, cause)| cause)
}

fn outcome(outcome: Option<Outcome>) -> &'static str {
    match outcome {
        None => "…",
        Some(Outcome::Done) => "✓",
        Some(Outcome::Failed) => "failed",
        Some(Outcome::Blocked) => "blocked",
        Some(Outcome::Cut) => "stopped",
        Some(Outcome::Unknown) => "outcome unknown",
    }
}

/// Show hidden and direction-changing characters, as the terminal does.
fn visible(text: &str) -> String {
    let mut out = Vec::new();
    let _ = lines::write_answer(&mut out, text);
    String::from_utf8_lossy(&out).into_owned()
}

/// The text of a question, and the whole action if the text has only its start.
fn question(tool: &str, arguments: &str, reason: QuestionReason) -> (String, Option<String>) {
    let mut text = format!("**Permission needed: {}**", visible(tool));
    match reason {
        QuestionReason::Permission => {}
        QuestionReason::Unknown => {
            text += "\n\nThe earlier attempt may already have succeeded. You can review a retry. It asks again before it runs.";
        }
        QuestionReason::RetryPermission => {
            text += "\n\nThe earlier attempt may already have succeeded. This could repeat its effects.";
        }
    }
    let arguments = visible(arguments);
    let mut action = file_edit_preview(tool, &arguments)
        .map(|preview| visible(&preview) + "\n\n")
        .unwrap_or_default();
    action += &arguments;
    if text::units(&action) <= ACTION {
        return (format!("{text}\n\n{}", text::fenced(&action)), None);
    }
    let start = text::fenced(text::start_of(&action, PREVIEW));
    let text = format!(
        "{text}\n\nThis is only the start. The file above holds the whole action.\n\n{start}"
    );
    (text, Some(action))
}

/// The request that an event answers.
fn answered(event: &Event) -> Option<u64> {
    serde_json::to_value(event).ok()?.get("id")?.as_u64()
}

impl Worker {
    fn new(
        gateway: Arc<Gateway>,
        scope: Scope,
        inbound: UnboundedReceiver<(Option<i64>, Inbound)>,
        out: UnboundedSender<Out>,
        lives: UnboundedSender<(u64, Life)>,
    ) -> Self {
        Self {
            gateway,
            scope,
            inbound,
            out,
            lives,
            generation: 0,
            next: 0,
            jobs: VecDeque::new(),
            retry: None,
            deferred: VecDeque::new(),
            cancelled: Vec::new(),
            live: Live::default(),
            ending: Vec::new(),
            model: None,
            planning: false,
            album: None,
            early: Vec::new(),
            used: Instant::now(),
            shut: false,
        }
    }

    async fn serve(&mut self, events: &mut UnboundedReceiver<(u64, Life)>) {
        loop {
            let idle = self.used + self.gateway.idle;
            tokio::select! {
                message = self.inbound.recv() => match message {
                    Some((update, message)) => {
                        if !matches!(&message, Inbound::File(sent) if !sent.addressed) {
                            self.used = Instant::now();
                            if update.is_some() {
                                self.post(Out::Contact);
                            }
                        }
                        if matches!(message, Inbound::Text(Command::Stop, _)) {
                            self.stop(update);
                        } else {
                            self.deferred.push_back((update, message));
                        }
                    }
                    None => break,
                },
                () = tokio::time::sleep_until(self.retry.unwrap_or(idle)), if self.retry.is_some() => {
                    self.retry = None;
                    self.save_stops();
                }
                // Drain deferred messages even when there is no more traffic.
                () = std::future::ready(()), if self.retry.is_none() && !self.deferred.is_empty() => {}
                Some((generation, life)) = events.recv() => {
                    // A session that was left can still have something to say.
                    if generation == self.generation {
                        self.observe(life);
                    }
                }
                jobs = arrived(&mut self.jobs) => {
                    let (update, speaker, _) = self.jobs.pop_front().unwrap_or((None, None, Job::Refresh));
                    if let Some(id) = update {
                        self.gateway.complete(id);
                    }
                    for job in jobs.into_iter().rev() {
                        let job = self.settled(job);
                        self.jobs.push_front((None, speaker.clone(), job));
                    }
                    self.used = Instant::now();
                    self.typing();
                }
                () = tokio::time::sleep_until(idle), if self.idle() => self.leave(End::Idle, ""),
            }
            if self.retry.is_none()
                && let Some((id, message)) = self.deferred.pop_front()
            {
                self.hear(id, message).await;
            }
            if self.retry.is_none() {
                self.pump();
            }
        }
    }

    fn post(&self, out: Out) {
        // The outbox outlives the worker.
        let _ = self.out.send(out);
    }

    fn say(&self, text: impl Into<String>) {
        self.post(Out::Say(text.into()));
    }

    /// An answer of the model, aloud if someone wants that.
    fn answer(&mut self, run: &str, before: Option<&str>, text: String) {
        let wished = wished(&mut self.live.aloud, run, before);
        let aloud = wished || self.gateway.state().aloud(self.scope);
        self.post(if aloud {
            Out::Speak(text)
        } else {
            Out::Say(text)
        });
    }

    /// A voice message is ordinary input. It never answers an open question, which
    /// stays as it is until someone uses its buttons.
    fn settled(&self, job: Job) -> Job {
        let Job::Heard(text, when) = job else {
            return job;
        };
        if self.live.asks.values().all(|ask| ask.sent.is_some()) {
            return Job::Say(text, when);
        }
        self.note("A voice message cannot approve or refuse an action. Use the buttons of the question. What you said follows after that.");
        Job::Say(text, When::Follow)
    }

    fn note(&self, text: impl Into<String>) {
        self.post(Out::Note(text.into()));
    }

    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn working(&self) -> bool {
        self.live.run.is_some() || self.live.sent.is_some() || !self.jobs.is_empty()
    }

    /// Whether the model works or is about to. A new message then belongs to
    /// that work.
    fn engaged(&self) -> bool {
        let sent = self.live.sent.iter().map(|sent| &sent.job);
        self.live.run.is_some()
            || sent
                .chain(self.jobs.iter().map(|(_, _, job)| job))
                .any(Job::works)
    }

    /// A command in the background is work as well, and closing would end it.
    fn idle(&self) -> bool {
        self.live.core.is_some() && self.live.ready && !self.working() && self.live.tasks.is_empty()
    }

    /// This chat's session, assigned on first use.
    fn route(&self) -> Route {
        let (route, saved) = route(&self.gateway, self.scope);
        self.warn(saved);
        route
    }

    fn fresh(&self) -> Route {
        fresh(&self.gateway, self.scope)
    }

    fn assign(&mut self, route: Route) {
        // Nobody has heard yet whether this session opens.
        self.shut = false;
        let saved = self.gateway.state().set_route(self.scope.key(), route);
        self.warn(saved);
    }

    fn warn(&self, saved: std::io::Result<()>) {
        if let Err(error) = saved {
            self.gateway
                .bot
                .log(&format!("telegram/state.json: {error}"));
            self.say("The session could not be saved. After a restart this chat may go back to an earlier one.");
        }
    }

    /// Give up the current process. Nothing it still reports is shown.
    fn leave(&mut self, how: End, why: &str) {
        self.generation += 1;
        self.settle(None, why);
        let session = self.route().session;
        let live = std::mem::take(&mut self.live);
        if let Some(core) = live.core {
            self.ending.push((session, core.end(how)));
        }
        self.post(Out::Progress(None));
        self.post(Out::Typing(false));
    }

    fn open(&mut self) {
        let Route { session, folder } = self.route();
        self.ending.retain(|(_, core)| !core.is_finished());
        let (same, others) = std::mem::take(&mut self.ending)
            .into_iter()
            .partition(|(ending, _)| *ending == session);
        self.ending = others;
        let same: Vec<_> = same;
        let launch = Launch {
            program: &self.gateway.program,
            folder,
            paths: &self.gateway.paths,
            session: &session,
            origin: self.scope.key(),
            after: same.into_iter().map(|(_, core)| core).collect(),
        };
        let core = Core::open(launch, self.generation, self.lives.clone());
        self.live.core = Some(core);
    }

    fn request(&mut self, request: Request) {
        if let Some(core) = &self.live.core {
            core.send(request);
        }
    }

    /// Send the next job once Core has answered the last one.
    fn pump(&mut self) {
        if matches!(
            self.jobs.front().map(|(_, _, job)| job),
            None | Some(Job::Wait { .. })
        ) {
            return;
        }
        if self.live.core.is_none() {
            self.open();
        }
        while self.live.ready && self.live.sent.is_none() && self.live.stopping.is_none() {
            let wait = |(_, _, job): &mut Queued| !matches!(job, Job::Wait { .. });
            let Some((update, speaker, job)) = self.jobs.pop_front_if(wait) else {
                return;
            };
            if !self.start(update, &[]) {
                if self.retry.is_some() {
                    self.jobs.push_front((update, speaker, job));
                    return;
                }
                continue;
            }
            let job = match job {
                Job::Aloud(text) if !self.gateway.voice.speaks() => {
                    self.note(SILENT);
                    Job::Fresh(text)
                }
                job => job,
            };
            let id = self.id();
            let run = self.live.run.clone();
            let request = match (&job, &run) {
                (Job::Refresh, _) => Ok(Request::Status { id }),
                (Job::Fresh(text), None) if let Some(door) = lines::slashless(text, id) => Ok(door),
                (
                    Job::Say(text, _) | Job::Heard(text, _) | Job::Fresh(text) | Job::Aloud(text),
                    None,
                ) => Ok(Request::Prompt {
                    id,
                    text: text.clone(),
                    files: Vec::new(),
                    speaker: None,
                }),
                (
                    Job::Files {
                        text, files, when, ..
                    },
                    run,
                ) => Ok(match run.clone() {
                    None => Request::Prompt {
                        id,
                        text: text.clone(),
                        files: files.clone(),
                        speaker: None,
                    },
                    Some(run) => Request::Words {
                        id,
                        run,
                        when: *when,
                        text: text.clone(),
                        files: files.clone(),
                        speaker: None,
                    },
                }),
                // It was not taken.
                (Job::Wait { .. }, _) => return,
                (Job::Say(text, when) | Job::Heard(text, when), Some(run)) => Ok(Request::Words {
                    id,
                    run: run.clone(),
                    when: *when,
                    text: text.clone(),
                    files: Vec::new(),
                    speaker: None,
                }),
                (Job::Fresh(text) | Job::Aloud(text), Some(run)) => Ok(Request::Words {
                    id,
                    run: run.clone(),
                    when: When::Interrupt,
                    text: text.clone(),
                    files: Vec::new(),
                    speaker: None,
                }),
                (Job::Line(line), run) => match lines::door(line, id) {
                    Some(request) => Ok(request),
                    None => lines::command(&line.replace(['\r', '\n'], " "), id, run.as_deref()),
                },
            };
            match request {
                Ok(request) => {
                    self.live.sent = Some(Asked {
                        update,
                        speaker: speaker.clone(),
                        id,
                        job,
                        run,
                    });
                    self.request(request.from_speaker(speaker));
                }
                Err(why) => {
                    self.note(if why == "unknown command" {
                        "Unknown command. See /help."
                    } else {
                        why
                    });
                    if let Some(id) = update {
                        self.gateway.complete(id);
                    }
                }
            }
        }
    }

    fn start(&mut self, update: Option<i64>, cancel: &[i64]) -> bool {
        let Some(id) = update else { return true };
        match self.gateway.state().start(id, cancel) {
            Ok(started) => started,
            Err(error) => {
                self.gateway
                    .bot
                    .log(&format!("cannot start Telegram update {id}: {error}"));
                self.retry = Some(Instant::now() + super::FLUSH);
                false
            }
        }
    }

    async fn hear(&mut self, update: Option<i64>, message: Inbound) {
        // A prompt can wait behind a file, a report or another request. Claim
        // it only when pump can actually hand it to Core.
        let cancel: Vec<_> = if matches!(message, Inbound::Text(Command::New, _)) {
            self.jobs.iter().filter_map(|(id, _, _)| *id).collect()
        } else {
            Vec::new()
        };
        match message {
            Inbound::Text(Command::Say(text), by) => return self.words(update, by, text),
            Inbound::Text(Command::Follow(text), by) => {
                return self.queue(update, by, Job::Say(text, When::Follow));
            }
            Inbound::Text(Command::Line(line), by) => {
                return self.jobs.push_back((update, by, Job::Line(line)));
            }
            Inbound::Text(Command::Voice(Voice::Once(text)), by) => {
                return self.queue(update, by, Job::Aloud(text));
            }
            _ if !self.start(update, &cancel) => {
                if self.retry.is_some() {
                    self.deferred.push_front((update, message));
                }
                return;
            }
            Inbound::Text(Command::Voice(wish), _) => self.voice(wish),
            Inbound::File(sent) => return self.file(update, sent),
            Inbound::Sticker => self.note("Psyche does not read stickers."),
            Inbound::Hold(jobs) => {
                self.jobs
                    .push_back((None, None, Job::Wait { jobs, works: false }))
            }
            Inbound::Open if self.live.core.is_none() => {
                self.jobs.push_back((None, None, Job::Refresh));
            }
            Inbound::Open => {}
            Inbound::Press { id, token, allow } => self.press(id, &token, allow),
            Inbound::Text(Command::New, _) => self.new_session(),
            Inbound::Text(Command::Stop, _) => unreachable!("handled on arrival"),
            Inbound::Text(Command::Sessions, _) => self.list().await,
            Inbound::Text(Command::Resume(chosen), _) if chosen.is_empty() => self.list().await,
            Inbound::Text(Command::Resume(chosen), _) => self.resume(&chosen).await,
            Inbound::Text(Command::Status, _) => self.status(),
            Inbound::Text(Command::SetHome, _) => self.set_home(),
            Inbound::Text(Command::Help, _) => self.note(help()),
            Inbound::Text(Command::Unknown, _) => self.note("Unknown command. See /help."),
        }
        if let Some(id) = update {
            self.gateway.complete(id);
        }
    }

    fn queue(&mut self, update: Option<i64>, speaker: Option<Speaker>, job: Job) {
        self.jobs.push_back((update, speaker, job));
        self.post(Out::Typing(self.live.asks.is_empty()));
    }

    fn words(&mut self, update: Option<i64>, speaker: Option<Speaker>, text: String) {
        self.queue(
            update,
            speaker,
            if self.engaged() {
                Job::Say(text, When::Interrupt)
            } else {
                Job::Fresh(text)
            },
        );
    }

    fn voice(&mut self, wish: Voice) {
        let speaks = self.gateway.voice.speaks();
        match wish {
            Voice::Once(_) => unreachable!("queued with other prompts"),
            Voice::Show => {
                let aloud = self.gateway.state().aloud(self.scope);
                let mut text = String::from(match (aloud, speaks) {
                    (true, true) => "Answers in this chat are voice messages.",
                    (false, _) => "Answers in this chat are text.",
                    (true, false) => SILENT,
                });
                text += if self.gateway.voice.listens() {
                    " Your voice messages are written down."
                } else {
                    " Your voice messages go to the model as recordings."
                };
                text += "\n\n/voice audio - answer aloud\n/voice text - answer with text\n/voice MESSAGE - say only the answer to this message aloud";
                if aloud || speaks {
                    self.note(text);
                } else {
                    self.note(format!("{text}\n\n{SILENT}"));
                }
            }
            Voice::Aloud(on) => {
                let saved = self.gateway.state().set_aloud(self.scope, on);
                self.note(match (saved, on) {
                    (Err(_), _) => "The setting could not be saved. Try again.".into(),
                    (Ok(()), false) => "Answers in this chat are text now.".into(),
                    (Ok(()), true) if speaks => {
                        "Answers in this chat are voice messages now. Code, tables and links still come as text. /voice text switches back.".into()
                    }
                    (Ok(()), true) => format!("Saved. {SILENT}"),
                });
            }
            Voice::Unknown => self.note("Use /voice text, /voice audio or /voice MESSAGE."),
        }
    }

    fn set_home(&self) {
        let saved = self.gateway.state().set_home(self.scope);
        self.note(match saved {
            Ok(()) => "This is now the home chat. Reports that are promised outside Telegram come here. What is promised in a chat comes back to that chat.",
            Err(_) => "The home chat could not be saved. Try again.",
        });
    }

    /// Load a file beside the conversation. Its message keeps its place.
    fn file(&mut self, update: Option<i64>, sent: Sent) {
        let sent = match (&self.album, sent.album.clone()) {
            (Some((open, more)), Some(album)) if *open == album => match more.send(sent) {
                Ok(()) => {
                    if let Some(id) = update {
                        self.gateway.complete(id);
                    }
                    return;
                }
                // The album is complete, and this one is late.
                Err(late) => late.0,
            },
            _ => sent,
        };
        // Only another picture of the same album can still name the bot.
        self.early.retain(|early| early.album == sent.album);
        if !sent.addressed {
            if let Some(id) = update {
                self.gateway.complete(id);
            }
            return self.early.push(sent);
        }
        let (more, rest) = unbounded_channel();
        let album = sent.album.clone();
        let speaker = sent.speaker.clone();
        let mut all = std::mem::take(&mut self.early);
        all.push(sent);
        let rest = album.is_some().then_some(rest);
        self.album = album.map(|album| (album, more));
        let (mut done, jobs) = oneshot::channel();
        let (gateway, out) = (self.gateway.clone(), self.out.clone());
        tokio::spawn(async move {
            // After /stop or /new nobody waits, and the files go with their folder.
            let loaded = tokio::select! {
                () = done.closed() => return,
                loaded = files::fetch(&gateway, all, rest) => loaded,
            };
            let (jobs, note) = match loaded {
                Ok(loaded) => (vec![loaded.job], loaded.note),
                Err(cause) => (vec![], Some(format!("{cause} Nothing was sent to Psyche."))),
            };
            if let Some(note) = note {
                let _ = out.send(Out::Note(note));
            }
            let _ = done.send(jobs);
        });
        self.queue(update, speaker, Job::Wait { jobs, works: true });
    }

    /// Drop what waits, and say how much. A report that is about to arrive is no
    /// work, and what comes after it still waits for its record.
    fn drop_jobs(&mut self) -> usize {
        let before = self.jobs.len();
        self.jobs.retain(|(update, _, job)| {
            if let Some(id) = update {
                self.gateway.complete(*id);
            }
            matches!(job, Job::Wait { works: false, .. })
        });
        before - self.jobs.len()
    }

    fn new_session(&mut self) {
        let stopped = self.drop_jobs() > 0 || self.live.run.is_some() || self.live.sent.is_some();
        self.leave(End::Now, "Cancelled");
        self.model = None;
        self.planning = false;
        let route = self.fresh();
        let id = route.session.clone();
        self.assign(route);
        let before = if stopped {
            "Stopped the earlier work. "
        } else {
            ""
        };
        self.say(format!("{before}New session `{id}`."));
    }

    fn save_stops(&mut self) {
        if self.cancelled.is_empty() {
            return;
        }
        match self.gateway.state().complete_many(&self.cancelled) {
            Ok(()) => self.cancelled.clear(),
            Err(error) => {
                self.gateway
                    .bot
                    .log(&format!("cannot save Telegram stop: {error}"));
                self.retry
                    .get_or_insert_with(|| Instant::now() + super::FLUSH);
            }
        }
    }

    fn stop(&mut self, update: Option<i64>) {
        self.cancelled.extend(update);
        self.cancelled
            .extend(self.jobs.iter_mut().filter_map(|(id, _, _)| id.take()));
        let before = self.deferred.len();
        self.deferred.retain(|(id, message)| {
            if matches!(
                message,
                Inbound::File(_)
                    | Inbound::Text(
                        Command::Say(_)
                            | Command::Follow(_)
                            | Command::Line(_)
                            | Command::Voice(Voice::Once(_)),
                        _
                    )
            ) {
                self.cancelled.extend(*id);
                return false;
            }
            true
        });
        let dropped = self.drop_jobs() + before - self.deferred.len();
        // Make one attempt before acting. Disk failure must never delay a stop
        // until the next retry, or cause a second stop on recovery.
        self.save_stops();
        let run = self.live.run.clone();
        match (run, self.live.stopping) {
            (Some(run), None) => {
                let id = self.id();
                self.live.stopping = Some(id);
                self.live.stop = Some(id);
                self.request(Request::Stop { id, run });
            }
            (Some(_), Some(_)) => {
                self.leave(End::Now, "Cancelled");
                self.say("Ended the process. Your next message opens the session again.");
            }
            // Core has not said yet whether it took the message.
            (None, _) if dropped > 0 || self.live.sent.is_some() => {
                self.leave(End::Now, "Cancelled");
                self.say("Stopped.");
            }
            (None, _) => self.note("Nothing is running."),
        }
    }

    async fn list(&self) {
        let rows = match sessions(self.gateway.sessions.clone()).await {
            Ok(rows) => rows,
            Err(cause) => return self.note(cause),
        };
        let current = self.route().session;
        let mut text = String::from("Recent sessions. Continue one with /resume ID.\n");
        let known = listing::ordered(&rows).into_iter();
        let known =
            known.filter(|row| !row.damaged && (row.title.is_some() || row.about.is_some()));
        let mut count = 0;
        for row in known.take(LISTED) {
            count += 1;
            let state = if row.id == current {
                "this chat"
            } else if row.end.is_empty() {
                "unfinished"
            } else {
                &row.end
            };
            text += &format!("\n{}\n{} ({state})\n", title(row), row.id);
        }
        self.note(if count == 0 {
            "No sessions yet."
        } else {
            &text
        });
    }

    async fn resume(&mut self, chosen: &str) {
        if self.working() {
            return self.note("Wait for the current work to finish or use /stop first.");
        }
        let rows = match sessions(self.gateway.sessions.clone()).await {
            Ok(rows) => rows,
            Err(cause) => return self.note(cause),
        };
        let id = match listing::resolve(&rows, Some(chosen)) {
            Ok(id) => id,
            Err(why) => return self.note(format!("Cannot resume: {why}. See /sessions.")),
        };
        if id == self.route().session {
            return self.note("This chat already uses that session.");
        }
        let row = rows.iter().find(|row| row.id == id);
        // The session keeps the folder it was opened in.
        let folder = row
            .and_then(|row| row.folder.as_ref())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.gateway.folder.clone());
        self.leave(End::Idle, "Closed");
        self.model = None;
        self.planning = false;
        self.assign(Route {
            session: id.into(),
            folder,
        });
        self.note(format!("Continuing {id}\n{}", row.map_or("", title)));
        // Unfinished work and its questions come back now.
        self.jobs.push_back((None, None, Job::Refresh));
    }

    fn status(&self) {
        let Route { session, folder } = self.route();
        let live = &self.live;
        let state = if live.stopping.is_some() {
            "stopping"
        } else if live.asks.values().any(|ask| ask.sent.is_none()) {
            "waiting for your answer"
        } else if self.working() {
            "working"
        } else {
            "idle"
        };
        let mut text = format!(
            "Session: {session}\nFolder: {}\nState: {state}",
            folder.display()
        );
        if self.planning {
            text += "\nPlan mode: on";
        }
        if self.gateway.state().aloud(self.scope) {
            text += "\nAnswers: aloud";
        }
        if !self.jobs.is_empty() {
            text += &format!("\nWaiting messages: {}", self.jobs.len());
        }
        text += "\n";
        text += &match &self.model {
            Some((model, effort)) => lines::model_line(model, effort.as_deref()),
            None => "Model: known once the session is open.".into(),
        };
        self.note(text);
    }

    fn press(&mut self, press: String, token: &str, allow: bool) {
        let id = self.id();
        let mut request = None;
        let shown = match self.live.asks.get_mut(token) {
            None => "This question is no longer open.",
            Some(ask) if ask.sent.is_some() => "Already answered.",
            Some(ask) => {
                ask.sent = Some((id, allow));
                request = Some(Request::Decision {
                    id,
                    run: ask.run.clone(),
                    act: ask.act,
                    revision: ask.revision,
                    permission: ask.permission.clone(),
                    allow,
                    refusal_reason: None,
                });
                if allow { "Allowed" } else { "Denied" }
            }
        };
        if let Some(request) = request {
            self.request(request);
        }
        // The button waits for this, so it does not queue behind messages.
        let bot = self.gateway.bot.clone();
        let answer = json!({"callback_query_id": press, "text": shown});
        tokio::spawn(async move {
            if let Err(error) = bot.call("answerCallbackQuery", &answer).await {
                bot.log(&format!("answerCallbackQuery: {error}"));
            }
        });
        self.typing();
    }

    fn typing(&self) {
        let asking = self.live.asks.values().any(|ask| ask.sent.is_none());
        self.post(Out::Typing(self.live.run.is_some() && !asking));
    }

    fn close(&mut self, token: String, why: &str) {
        if self.live.asks.remove(&token).is_some() {
            let outcome = why.into();
            self.post(Out::Settle { token, outcome });
        }
    }

    /// Close the questions of one run, or all of them.
    fn settle(&mut self, run: Option<&str>, why: &str) {
        let asks = &self.live.asks;
        let closed: Vec<_> = asks
            .iter()
            .filter(|(_, ask)| run.is_none_or(|run| ask.run == run))
            .map(|(token, ask)| (token.clone(), ask.sent))
            .collect();
        for (token, sent) in closed {
            // Core took the decision even if its receipt is missing.
            let why = match sent {
                Some((_, true)) => "Allowed",
                Some((_, false)) => "Denied",
                None => why,
            };
            self.close(token, why);
        }
    }

    fn progress(&self) {
        let mut text = String::from("Working");
        for step in &self.live.steps {
            text += &format!("\n{}", visible(&step.tool));
            if let Some(about) = &step.about {
                text += &format!(" {}", visible(about));
            }
            text += &format!(" {}", outcome(step.outcome));
        }
        if let Some(retry) = &self.live.retrying {
            text += &format!("\n{retry}");
        }
        if !self.live.partial.trim().is_empty() {
            text += &format!("\n\n{}", self.live.partial.trim());
        }
        self.post(Out::Progress(Some(text)));
    }

    fn finish(&mut self, run: &str, why: &str) {
        self.settle(Some(run), why);
        // The next run can start before the end of this one is reported.
        if self.live.run.as_deref().is_none_or(|active| active == run) {
            self.live.run = None;
            self.live.stopping = None;
            self.live.steps.clear();
            self.live.partial.clear();
            self.live.retrying = None;
            self.live.aloud.retain(|wish| wish.run != run);
            self.post(Out::Typing(false));
            self.post(Out::Progress(None));
        }
    }

    fn begin(&mut self, run: String) {
        if self.live.run.as_ref() != Some(&run) {
            self.live.run = Some(run);
            self.live.stopping = None;
            self.live.steps.clear();
            self.live.partial.clear();
        }
        self.typing();
    }

    fn observe(&mut self, life: Life) {
        self.used = Instant::now();
        let event = match life {
            Life::Event(event) => *event,
            Life::Gone(cause) => return self.gone(&cause),
        };
        match &event {
            Event::TaskStarted { task } => _ = self.live.tasks.insert(task.clone()),
            Event::TaskEnded { task, .. } => _ = self.live.tasks.remove(task),
            _ => {}
        }
        let sent = match answered(&event) {
            Some(id) => self.live.sent.take_if(|sent| sent.id == id),
            None => None,
        };
        if let Some(id) = sent.as_ref().and_then(|asked| asked.update) {
            self.gateway.complete(id);
        }
        let replied = sent.is_some();
        match event {
            Event::Ready { version, .. } => {
                if version != 1 {
                    self.drop_jobs();
                    self.jobs.clear();
                    self.leave(End::Now, "Closed");
                    return self.say("The installed psyche speaks another protocol version.");
                }
                self.live.ready = true;
                self.shut = false;
                self.jobs.push_front((None, None, Job::Refresh));
            }
            Event::Status {
                run, model, effort, ..
            } => {
                if let Some(model) = model {
                    self.model = Some((model, effort));
                }
                if let Some(run) = run {
                    self.begin(run);
                }
            }
            Event::Accepted { run, message, .. } => {
                if let Some(Asked {
                    job: Job::Aloud(_), ..
                }) = &sent
                {
                    let run = run.clone();
                    self.live.aloud.push(Wish { run, message });
                }
                if let Some(Asked {
                    job: job @ (Job::Say(..) | Job::Fresh(_) | Job::Aloud(_) | Job::Files { .. }),
                    run: Some(earlier),
                    ..
                }) = sent
                    && earlier == run
                {
                    self.note(match job {
                        Job::Say(_, When::Follow)
                        | Job::Files {
                            when: When::Follow, ..
                        } => "Queued. It follows the current work.",
                        _ => "Redirected.",
                    });
                }
                self.begin(run);
            }
            Event::Text { text, .. } => {
                self.live.partial += &text;
                let kept = text::end_of(&self.live.partial, PARTIAL).to_owned();
                self.live.partial = kept;
                self.progress();
            }
            // The next note replaces it, as the answer does at the end.
            Event::Progress { text, .. } => {
                self.live.partial = text::start_of(&text, PARTIAL).to_owned();
                self.progress();
            }
            Event::ToolStarted {
                call, tool, about, ..
            } => {
                self.live.retrying = None;
                self.live.steps.push_back(Step {
                    call,
                    tool,
                    about,
                    outcome: None,
                });
                if self.live.steps.len() > STEPS {
                    self.live.steps.pop_front();
                }
                self.progress();
            }
            Event::ToolEnded { call, outcome, .. } => {
                let step = self.live.steps.iter_mut().find(|step| step.call == call);
                if let Some(step) = step {
                    step.outcome = Some(outcome);
                    self.progress();
                }
            }
            Event::Retrying {
                after_ms, reason, ..
            } => {
                let seconds = after_ms.div_ceil(1000);
                self.live.retrying = Some(format!("Retrying in {seconds} s: {reason}"));
                self.progress();
            }
            Event::Permission {
                run,
                act,
                revision,
                permission,
                tool,
                arguments,
                reason,
                ..
            } => {
                let old = self.live.asks.iter();
                let old = old.filter(|(_, ask)| ask.run == run && ask.act == act);
                let old: Vec<_> = old.map(|(token, _)| token.clone()).collect();
                for token in old {
                    self.close(token, "Replaced by a newer question");
                }
                let seed = format!(
                    "{} {} {} {run} {act} {revision} {permission}",
                    self.scope.key(),
                    self.route().session,
                    self.generation,
                );
                let token = short_hash(&format!("{seed} {}", super::state::now_ms()));
                let (text, file) = question(&tool, &arguments, reason);
                let (allow, deny) = match reason {
                    QuestionReason::Permission => ("Allow", "Deny"),
                    QuestionReason::Unknown => ("Review retry", "Skip"),
                    QuestionReason::RetryPermission => ("Allow retry", "Skip"),
                };
                self.live.asks.insert(
                    token.clone(),
                    Ask {
                        run: run.clone(),
                        act,
                        revision,
                        permission,
                        sent: None,
                    },
                );
                self.post(Out::Ask(Question {
                    token,
                    text,
                    file,
                    allow,
                    deny,
                }));
                self.begin(run);
            }
            Event::PermissionClosed {
                run,
                act,
                revision,
                permission,
                ..
            } => {
                let same = |ask: &Ask| {
                    ask.run == run
                        && ask.act == act
                        && ask.revision == revision
                        && ask.permission == permission
                        // The receipt of a decision says more.
                        && ask.sent.is_none()
                };
                let token = self.live.asks.iter().find(|(_, ask)| same(ask));
                if let Some(token) = token.map(|(token, _)| token.clone()) {
                    self.close(token, "Closed");
                }
                self.typing();
            }
            Event::Decision { id, taken, .. } => {
                self.decided(
                    id,
                    if taken {
                        None
                    } else {
                        Some("Answered too late")
                    },
                );
            }
            Event::Answered { run, before, text } => self.answer(&run, Some(&before), text),
            Event::Done { run, answer, .. } => {
                if answer.trim().is_empty() {
                    self.say("Finished without a text answer.");
                } else {
                    self.answer(&run, None, answer);
                }
                self.finish(&run, "Closed");
            }
            Event::Stopped { run, .. } => {
                self.say("Stopped.");
                self.finish(&run, "Cancelled");
            }
            Event::StillRunning { .. } => {
                self.say("The stop is not confirmed and a tool may still be running. Use /stop again to end the process.");
            }
            Event::Error { id, run, cause, .. } => self.failed(id, run, &cause, sent),
            Event::Mode { id, mode } => {
                self.planning = mode == WorkMode::Plan;
                if id != 0 {
                    self.note(lines::mode_line(mode));
                }
            }
            Event::Skills {
                skills,
                skipped,
                left_out,
                ..
            } => self.note(lines::skill_lines(&skills, skipped, &left_out).join("\n")),
            Event::SkillAdded { skill, project, .. } => {
                self.note(lines::skill_added(&skill, project));
            }
            Event::ModelChanged { model, effort, .. } => {
                self.note(lines::model_line(&model, effort.as_deref()));
                self.model = Some((model, effort));
            }
            Event::Usage { .. }
            | Event::Closed { .. }
            // The agent has just said the same in this chat.
            | Event::PromiseBooked { .. }
            | Event::Replayed { .. }
            | Event::Debug { .. }
            | Event::Models { .. }
            | Event::Placed { .. }
            | Event::ToolProgress { .. }
            | Event::TaskStarted { .. }
            // The progress message already names the `delegate` step.
            | Event::ChildStarted { .. }
            | Event::ChildActivity { .. }
            | Event::ChildEnded { .. } => {}
            // The rest reads as in the line client.
            event => {
                // The progress message can quote what was withdrawn.
                if matches!(event, Event::Forgotten { .. }) && self.live.run.is_some() {
                    self.live.partial.clear();
                    for step in &mut self.live.steps {
                        step.about = None;
                    }
                    self.progress();
                }
                let mut shown = Vec::new();
                if lines::display(&event, &mut shown).is_ok() {
                    self.note(String::from_utf8_lossy(&shown));
                }
            }
        }
        if replied {
            self.typing();
        }
    }

    /// A decision has its receipt, or Core refused it.
    fn decided(&mut self, id: u64, failed: Option<&str>) {
        let mut asks = self.live.asks.iter();
        let found = asks.find_map(|(token, ask)| match ask.sent {
            Some((sent, allow)) if sent == id => Some((token.clone(), allow)),
            _ => None,
        });
        if let Some((token, allow)) = found {
            let outcome = failed.unwrap_or(if allow { "Allowed" } else { "Denied" });
            self.close(token, outcome);
        }
    }

    fn failed(&mut self, id: Option<u64>, run: Option<String>, cause: &str, sent: Option<Asked>) {
        if let Some(id) = id {
            self.decided(id, Some("Not accepted"));
            self.live.stopping.take_if(|stopping| *stopping == id);
        }
        // The run ended by itself before the stop arrived. Its answer is there.
        if run.is_none() && self.live.run.is_none() && id.is_some() && id == self.live.stop {
            return;
        }
        // The run ended or began while the message was on its way.
        if run.is_none()
            && let Some(Asked {
                speaker,
                job: job @ (Job::Say(..) | Job::Fresh(_) | Job::Aloud(_) | Job::Files { .. }),
                run: meant,
                ..
            }) = sent
            && meant != self.live.run
        {
            return self.jobs.push_front((None, speaker, job));
        }
        self.say(format!("Error: {}", visible(cause)));
        if let Some(run) = run {
            self.finish(&run, "Closed");
        } else {
            self.typing();
        }
    }

    fn gone(&mut self, cause: &str) {
        let opened = self.live.ready;
        let worked = self.live.run.is_some() || self.live.sent.is_some();
        // A session that cannot open would fail the same way for each job.
        let mut news = false;
        if !opened {
            let asked = self
                .jobs
                .iter()
                .any(|(_, _, job)| !matches!(job, Job::Refresh | Job::Wait { works: false, .. }));
            news = self.drop_jobs() > 0 && (asked || !self.shut);
            self.jobs.clear();
            self.shut |= news;
        }
        self.live.core = None;
        self.leave(End::Now, "Closed");
        self.gateway
            .bot
            .log(&format!("{}: {cause}", self.scope.key()));
        if opened && worked {
            self.say(format!(
                "Psyche ended during this work: {}\n\nCheck what happened before you ask again. Your next message opens the session.",
                visible(cause)
            ));
        } else if news {
            self.say(format!(
                "The session did not open: {}\n\nNothing was sent to it. Try again, or use /new.",
                visible(cause)
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn stop_does_not_wait_for_a_failed_inbox_write() {
        use crate::telegram::State;
        use std::{fs, time::Duration};
        use tokio::time::timeout;

        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("telegram");
        let hidden = home.path().join("unavailable");
        let mut state = State::open(&folder).unwrap();
        state
            .received((41..=43).map(|id| json!({"update_id":id})).collect())
            .unwrap();
        let gateway = crate::telegram::test_gateway(folder.clone(), state);
        let (send, inbound) = unbounded_channel();
        let (out, mut notes) = unbounded_channel();
        let (lives, mut events) = unbounded_channel();
        let mut worker = Worker::new(gateway, Scope::Private(1), inbound, out, lives);
        worker.begin("running".into());
        fs::rename(&folder, &hidden).unwrap();
        for (id, command) in [
            (41, Command::Help),
            (42, Command::Follow("later".into())),
            (43, Command::Stop),
        ] {
            assert!(send.send((Some(id), Inbound::Text(command, None))).is_ok());
        }
        assert!(
            timeout(Duration::from_secs(1), worker.serve(&mut events))
                .await
                .is_err()
        );
        assert!(worker.live.stopping.is_some());
        assert!(worker.jobs.is_empty());
        assert_eq!(worker.gateway.state().waiting().len(), 3);
        let event = Event::Text {
            run: "running".into(),
            text: "last words".into(),
        };
        assert!(worker.lives.send((0, Life::Event(Box::new(event)))).is_ok());
        assert!(
            timeout(Duration::from_secs(1), worker.serve(&mut events))
                .await
                .is_err()
        );
        assert_eq!(worker.live.partial, "last words");
        fs::rename(&hidden, &folder).unwrap();
        assert!(
            timeout(super::super::FLUSH * 2, worker.serve(&mut events))
                .await
                .is_err()
        );
        assert!(
            worker.live.stopping.is_some(),
            "a second stop would kill the process"
        );
        assert!(worker.jobs.is_empty());
        assert!(worker.gateway.state().waiting().is_empty());
        let mut help_count = 0;
        while let Ok(out) = notes.try_recv() {
            if matches!(out, Out::Note(text) if text == help()) {
                help_count += 1;
            }
        }
        assert_eq!(help_count, 1);
        drop(worker);
        assert!(State::open(&folder).unwrap().waiting().is_empty());
    }

    fn worker(folder: &std::path::Path) -> (Worker, UnboundedReceiver<Out>) {
        let state = super::super::State::open(folder).unwrap();
        let gateway = super::super::test_gateway(folder.into(), state);
        let (_, inbound) = unbounded_channel();
        let (out, said) = unbounded_channel();
        let (lives, _) = unbounded_channel();
        let worker = Worker::new(gateway, Scope::Private(1), inbound, out, lives);
        (worker, said)
    }

    #[tokio::test]
    async fn a_session_that_does_not_open_says_so_once_and_to_everyone_who_writes() {
        let home = tempfile::tempdir().unwrap();
        let (mut worker, mut said) = worker(home.path());
        let mut fails = |worker: &mut Worker, job: Job| {
            worker.jobs.push_back((None, None, job));
            worker.observe(Life::Gone("no such folder".into()));
            assert!(worker.jobs.is_empty());
            let said = std::iter::from_fn(|| said.try_recv().ok());
            said.filter(|out| matches!(out, Out::Say(text) if text.contains("did not open")))
                .count()
        };
        // Promised work opens the chat again every minute.
        let tries = [1, 2, 3].map(|_| fails(&mut worker, Job::Refresh));
        assert_eq!(tries, [1, 0, 0]);
        let written = [1, 2].map(|_| fails(&mut worker, Job::Fresh("hello".into())));
        assert_eq!(written, [1, 1]);
        assert_eq!(fails(&mut worker, Job::Refresh), 0);
        // Another session, or the same one after it was open, is news again.
        worker.assign(worker.fresh());
        assert_eq!(fails(&mut worker, Job::Refresh), 1);
        let ready = json!({"type":"ready","version":1,"session":"a","resumed":false});
        worker.observe(Life::Event(Box::new(
            serde_json::from_value(ready).unwrap(),
        )));
        worker.live.ready = false;
        assert_eq!(fails(&mut worker, Job::Refresh), 1);
    }

    #[test]
    fn a_question_shows_the_whole_action_or_attaches_it() {
        let (text, file) = question("shell", r#"{"command":"ls"}"#, QuestionReason::Permission);
        assert_eq!(file, None);
        assert_eq!(
            text,
            "**Permission needed: shell**\n\n```\n{\"command\":\"ls\"}\n```"
        );
        let long = json!({"path": "a", "content": "자두 ".repeat(3000)}).to_string();
        let (text, file) = question("write", &long, QuestionReason::Permission);
        assert_eq!(file.as_deref(), Some(long.as_str()));
        assert!(text::units(&text) < ACTION && text.contains("only the start"));
        let edit = r#"{"path":"a","edits":[{"oldText":"x","newText":"y"}]}"#;
        let (text, _) = question("edit", edit, QuestionReason::RetryPermission);
        assert!(text.contains("Lose: \"x\"") && text.contains(edit) && text.contains("repeat"));
        // Text cannot hide its direction from the person who decides.
        let (text, _) = question(
            "shell",
            "{\"command\":\"a\u{202e}b\"}",
            QuestionReason::Permission,
        );
        assert!(text.contains("\\u{202e}"));
    }

    #[test]
    fn only_a_job_with_a_message_keeps_the_next_one_from_a_door() {
        let line = |text: &str| Job::Line(text.into());
        let fresh = |text: &str| Job::Fresh(text.into());
        for job in [
            Job::Say("a".into(), When::Follow),
            fresh("count jars"),
            fresh("fw why?"),
            line("/fgsw build it"),
            line("/skill tdd fix it"),
        ] {
            assert!(job.works());
        }
        for job in [Job::Refresh, fresh("fw"), line("/fw"), line("/skill tdd")] {
            assert!(!job.works());
        }
    }

    #[test]
    fn each_wish_to_hear_an_answer_meets_its_own() {
        let wish = |message: &str| Wish {
            run: "2".into(),
            message: message.into(),
        };
        let mut open = vec![wish("9"), wish("12")];
        // An earlier run ends, or this one answered an earlier message.
        assert!(!wished(&mut open, "1", None));
        assert!(!wished(&mut open, "2", Some("8")));
        assert!(!wished(&mut open, "2", Some("9")));
        // The first answer comes before message 10, and that of 10 is text.
        assert!(wished(&mut open, "2", Some("10")));
        assert!(!wished(&mut open, "2", Some("12")));
        assert!(wished(&mut open, "2", None));
        assert!(open.is_empty());
    }

    #[test]
    fn session_ids_are_valid_and_differ() {
        let ids = [Scope::Private(1), Scope::Topic(-2, 3), Scope::Topic(-2, 4)].map(fresh_id);
        assert!(ids.iter().all(|id| crate::cli::valid_session(id)));
        assert!(ids[0] != ids[1] && ids[1] != ids[2]);
    }
}
