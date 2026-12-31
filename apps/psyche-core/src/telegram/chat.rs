// SPDX-License-Identifier: AGPL-3.0-only
//! One conversation on Telegram. It decides without waiting for the network
//! or the model, so /stop and /new always work.
use super::{
    Gateway,
    core::{Core, End, Launch, Life},
    outbox::{self, Out, Question},
    route::{Command, Scope, help},
    state::Route,
    text,
};
use crate::{
    lines,
    listing::{self, Row},
    live::App,
    program::{Backend as _, Failure},
    protocol::{Event, Outcome, QuestionReason, Request, When, WorkMode, file_edit_preview},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::Arc,
};
use tokio::{
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    task::JoinHandle,
    time::Instant,
};

const LISTED: usize = 10;
/// Tool lines and characters in the progress message.
const STEPS: usize = 6;
const PARTIAL: usize = 1500;
/// An action longer than this is sent as a file with the start as a preview.
const ACTION: usize = 3000;
const PREVIEW: usize = 1200;

pub enum Inbound {
    Text(String),
    Media,
    Press {
        id: String,
        token: String,
        allow: bool,
    },
}

enum Job {
    /// Goes to the model now, or after the current work.
    Say(String, When),
    /// A message sent while nothing ran. It may open a door without a slash.
    Fresh(String),
    Line(String),
    /// Ask a reopened session whether it still works on something.
    Refresh,
}

impl Job {
    /// Whether it gives the model work, unlike a setting or a list.
    fn works(&self) -> bool {
        let door = match self {
            Self::Say(..) => return true,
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
struct Sent {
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

/// What belongs to one process of the core. A new generation starts empty.
#[derive(Default)]
struct Live {
    core: Option<Core>,
    ready: bool,
    run: Option<String>,
    sent: Option<Sent>,
    stopping: Option<u64>,
    /// The last request to stop, also after its run ended.
    stop: Option<u64>,
    asks: HashMap<String, Ask>,
    steps: VecDeque<Step>,
    /// The latest words of the model beside its tools.
    partial: String,
    retrying: Option<String>,
}

pub struct Worker {
    gateway: Arc<Gateway>,
    scope: Scope,
    out: UnboundedSender<Out>,
    lives: UnboundedSender<(u64, Life)>,
    generation: u64,
    next: u64,
    jobs: VecDeque<Job>,
    live: Live,
    /// Processes that are still ending, by session.
    ending: Vec<(String, JoinHandle<()>)>,
    model: Option<(String, Option<String>)>,
    planning: bool,
    used: Instant,
}

/// Serve one conversation until the gateway closes `inbound`.
pub async fn run(gateway: Arc<Gateway>, scope: Scope, mut inbound: UnboundedReceiver<Inbound>) {
    let (out, queue) = unbounded_channel();
    let sender = tokio::spawn(outbox::run(gateway.bot.clone(), scope, queue));
    let (lives, mut events) = unbounded_channel();
    let mut worker = Worker {
        gateway,
        scope,
        out,
        lives,
        generation: 0,
        next: 0,
        jobs: VecDeque::new(),
        live: Live::default(),
        ending: Vec::new(),
        model: None,
        planning: false,
        used: Instant::now(),
    };
    loop {
        let idle = worker.used + worker.gateway.idle;
        tokio::select! {
            message = inbound.recv() => match message {
                Some(message) => worker.hear(message).await,
                None => break,
            },
            Some((generation, life)) = events.recv() => {
                // A session that was left can still have something to say.
                if generation == worker.generation {
                    worker.observe(life);
                }
            }
            () = tokio::time::sleep_until(idle), if worker.idle() => worker.leave(End::Idle, ""),
        }
        worker.pump();
    }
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
    fn post(&self, out: Out) {
        // The outbox outlives the worker.
        let _ = self.out.send(out);
    }

    fn say(&self, text: impl Into<String>) {
        self.post(Out::Say(text.into()));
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
        self.live.run.is_some() || sent.chain(&self.jobs).any(Job::works)
    }

    fn idle(&self) -> bool {
        self.live.core.is_some() && self.live.ready && !self.working()
    }

    /// This chat's session, assigned on first use.
    fn route(&self) -> Route {
        if let Some(route) = self.gateway.state().route(&self.scope.key()) {
            return route;
        }
        let route = self.fresh();
        self.assign(route.clone());
        route
    }

    fn fresh(&self) -> Route {
        Route {
            session: fresh_id(self.scope),
            folder: self.gateway.folder.clone(),
        }
    }

    fn assign(&self, route: Route) {
        let saved = self.gateway.state().set_route(self.scope.key(), route);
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
        if self.jobs.is_empty() {
            return;
        }
        if self.live.core.is_none() {
            self.open();
        }
        while self.live.ready && self.live.sent.is_none() && self.live.stopping.is_none() {
            let Some(job) = self.jobs.pop_front() else {
                return;
            };
            let id = self.id();
            let run = self.live.run.clone();
            let request = match (&job, &run) {
                (Job::Refresh, _) => Ok(Request::Status { id }),
                (Job::Fresh(text), None) if let Some(door) = lines::slashless(text, id) => Ok(door),
                (Job::Say(text, _) | Job::Fresh(text), None) => Ok(Request::Prompt {
                    id,
                    text: text.clone(),
                }),
                (Job::Say(text, when), Some(run)) => Ok(Request::Words {
                    id,
                    run: run.clone(),
                    when: *when,
                    text: text.clone(),
                }),
                (Job::Fresh(text), Some(run)) => Ok(Request::Words {
                    id,
                    run: run.clone(),
                    when: When::Interrupt,
                    text: text.clone(),
                }),
                (Job::Line(line), run) => match lines::door(line, id) {
                    Some(request) => Ok(request),
                    None => lines::command(&line.replace(['\r', '\n'], " "), id, run.as_deref()),
                },
            };
            match request {
                Ok(request) => {
                    self.live.sent = Some(Sent { id, job, run });
                    self.request(request);
                }
                Err("unknown command") => self.note("Unknown command. See /help."),
                Err(why) => self.note(why),
            }
        }
    }

    async fn hear(&mut self, message: Inbound) {
        self.used = Instant::now();
        match message {
            Inbound::Media => self.note("Only text reaches Psyche. The attachment was not read."),
            Inbound::Press { id, token, allow } => self.press(id, &token, allow),
            Inbound::Text(text) => match Command::read(&text) {
                Command::New => self.new_session(),
                Command::Stop => self.stop(),
                Command::Sessions => self.list().await,
                Command::Resume(chosen) if chosen.is_empty() => self.list().await,
                Command::Resume(chosen) => self.resume(&chosen).await,
                Command::Status => self.status(),
                Command::Help => self.note(help()),
                Command::Unknown => self.note("Unknown command. See /help."),
                Command::Say(text) if self.engaged() => {
                    self.queue(Job::Say(text, When::Interrupt));
                }
                Command::Say(text) => self.queue(Job::Fresh(text)),
                Command::Follow(text) => self.queue(Job::Say(text, When::Follow)),
                Command::Line(line) => self.jobs.push_back(Job::Line(line)),
            },
        }
    }

    fn queue(&mut self, job: Job) {
        self.jobs.push_back(job);
        self.post(Out::Typing(self.live.asks.is_empty()));
    }

    fn new_session(&mut self) {
        let stopped = self.working();
        self.jobs.clear();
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

    fn stop(&mut self) {
        let dropped = self.jobs.len();
        self.jobs.clear();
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
        self.jobs.push_back(Job::Refresh);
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
        let sent = match answered(&event) {
            Some(id) => self.live.sent.take_if(|sent| sent.id == id),
            None => None,
        };
        let replied = sent.is_some();
        match event {
            Event::Ready { version, .. } => {
                if version != 1 {
                    self.jobs.clear();
                    self.leave(End::Now, "Closed");
                    return self.say("The installed psyche speaks another protocol version.");
                }
                self.live.ready = true;
                self.jobs.push_front(Job::Refresh);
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
            Event::Accepted { run, .. } => {
                if let Some(Sent {
                    job: job @ (Job::Say(..) | Job::Fresh(_)),
                    run: Some(earlier),
                    ..
                }) = sent
                    && earlier == run
                {
                    self.note(match job {
                        Job::Say(_, When::Follow) => "Queued. It follows the current work.",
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
            Event::Answered { text, .. } => self.say(text),
            Event::Done { run, answer, .. } => {
                self.say(if answer.trim().is_empty() {
                    "Finished without a text answer.".into()
                } else {
                    answer
                });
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
                skills, skipped, ..
            } => self.note(lines::skill_lines(&skills, skipped).join("\n")),
            Event::SkillAdded { skill, project, .. } => {
                self.note(lines::skill_added(&skill, project));
            }
            Event::ModelChanged { model, effort, .. } => {
                self.note(lines::model_line(&model, effort.as_deref()));
                self.model = Some((model, effort));
            }
            Event::Usage { .. }
            | Event::Closed { .. }
            | Event::Replayed { .. }
            | Event::Debug { .. }
            | Event::Models { .. }
            | Event::Placed { .. }
            | Event::ToolProgress { .. }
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

    fn failed(&mut self, id: Option<u64>, run: Option<String>, cause: &str, sent: Option<Sent>) {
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
            && let Some(Sent {
                job: job @ (Job::Say(..) | Job::Fresh(_)),
                run: meant,
                ..
            }) = sent
            && meant != self.live.run
        {
            return self.jobs.push_front(job);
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
        let lost = if opened {
            0
        } else {
            std::mem::take(&mut self.jobs).len()
        };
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
        } else if lost > 0 {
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
        ] {
            assert!(job.works());
        }
        for job in [Job::Refresh, fresh("fw"), line("/fw"), line("/skill tdd")] {
            assert!(!job.works());
        }
    }

    #[test]
    fn session_ids_are_valid_and_differ() {
        let ids = [Scope::Private(1), Scope::Topic(-2, 3), Scope::Topic(-2, 4)].map(fresh_id);
        assert!(ids.iter().all(|id| crate::cli::valid_session(id)));
        assert!(ids[0] != ids[1] && ids[1] != ids[2]);
    }
}
