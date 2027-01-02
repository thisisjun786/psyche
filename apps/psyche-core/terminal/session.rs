// SPDX-License-Identifier: AGPL-3.0-only
//! One RPC process serves one session. Only the core can accept messages or decisions.
use crate::{
    activity::{Work, Worker},
    approval::Question,
    history::History,
    transcript::{Entry, Transcript},
};
use crossterm::event::KeyCode;
use psys::lines::{
    COMPACT_LINE, display, mode_line, model_line, skill_added, skill_lines, task_line,
};
use psys::protocol::{
    ClothoView, Event, ModelRoute, MoiraiView, Outcome, PieriaView, Request, Role, SkillView,
    Tally, VisibleMessage, When, WorkMode, WorkPart, provider_title,
};
use std::{collections::VecDeque, io, time::Duration};

struct Pending {
    run: String,
    act: u64,
    revision: u64,
    permission: String,
    question: Question,
    sent: Option<u64>,
}

/// What follows once the core has closed the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    Exit,
    New,
    Open(String),
    /// Copy the closed session and open the copy.
    Fork(Option<String>),
}

#[derive(Default)]
pub enum Close {
    #[default]
    Idle,
    Pending {
        id: u64,
        next: Next,
    },
    Confirmed(Next),
}

/// How to show the answer to a command the person typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    Status,
    History,
    /// In the words of the line client.
    Whole,
    /// Keep the list of skills for the menu and print nothing.
    Skills,
    /// The list for the model sheet. It keeps the last one after a refusal.
    Models,
    /// The screen asked by itself. Even a refusal is nobody's business.
    Quiet,
}

/// The last view of the background engines. An absent one does not run here.
pub struct Engines {
    /// Engines that keep failing, in one line.
    pub advisory: Option<String>,
    pub moirai: Option<Box<MoiraiView>>,
    pub pieria: Option<Box<PieriaView>>,
    pub cradle: Option<Box<ClothoView>>,
}

/// A message that waits for the end of the work before it.
pub struct Queued {
    run: String,
    message: String,
    pub text: String,
}

/// A message on its way to the core.
struct Sending {
    id: u64,
    text: String,
    /// Only for a message sent to a run.
    when: Option<When>,
}

/// How often the engines are looked at while a run goes on, and between runs.
const LOOK_BUSY: Duration = Duration::from_secs(2);
const LOOK_IDLE: Duration = Duration::from_secs(8);
/// Finished workers that stay on the board.
const RECENT: usize = 5;

#[derive(Default)]
pub struct Session {
    pub log: Transcript,
    pub name: String,
    /// What the conversation is called, for a person to recognize it by.
    pub title: Option<String>,
    /// The settings of the next request.
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The effort a person chose that core has not taken yet. It waits for the
    /// end of the work.
    pub next_effort: Option<String>,
    /// That choice on its way to the core.
    changing: Option<(u64, String)>,
    /// The effort that suits messages like the last one better.
    pub effort_hint: Option<String>,
    /// The subscription that answers. `None` for a gateway.
    pub provider: Option<String>,
    pub window: Option<u64>,
    pub tally: Tally,
    /// The time since the screen opened. The main loop moves it.
    pub now: Duration,
    /// What the active run is doing.
    pub work: Option<Work>,
    /// The model's list of the work, as core last accepted it.
    pub list: Vec<WorkPart>,
    /// Lists whose call has not ended, by call.
    listing: Vec<(String, Vec<WorkPart>)>,
    /// The workers that run, and the last few that ended.
    pub workers: Vec<Worker>,
    pub queued: Vec<Queued>,
    pub engines: Option<Engines>,
    /// A look at the engines is on its way.
    looking: bool,
    looked: Option<Duration>,
    /// The settings still have to be asked for.
    unsettled: bool,
    /// The question for them, which also tells whether a run goes on.
    settling: Option<u64>,
    pub run: Option<String>,
    pub stopping: Option<u64>,
    /// The core could not confirm the last stop of this run. The person may
    /// leave anyway.
    pub unconfirmed: bool,
    pub close: Close,
    pub refresh: bool,
    /// Core holds the mode. This only shows it.
    pub planning: bool,
    /// For the menu. `None` until it first needs them.
    pub skills: Option<Vec<SkillView>>,
    /// The routes and models of the last answer.
    pub routes: Option<Vec<ModelRoute>>,
    /// The model sheet waits for a fresh list.
    pub wants_models: bool,
    /// Whether anyone spoke, so there is something to return to.
    pub spoken: bool,
    /// Why the core said it cannot go on. It ends right after that.
    pub fatal: Option<String>,
    asked: Vec<(u64, Reply)>,
    asked_history: Option<u64>,
    sending: Option<Sending>,
    /// What the composer held before.
    pub history: History,
    /// The person's messages by number, to find a withdrawn one in `history`.
    said: Vec<(String, String)>,
    next: u64,
    queue: VecDeque<Pending>,
}

impl Session {
    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    pub fn waiting(&self) -> bool {
        self.starting() || self.sending.is_some() || !matches!(self.close, Close::Idle)
    }

    /// The core has not greeted the screen yet, or has not sent the earlier
    /// messages. Nothing can be sent until then.
    pub fn starting(&self) -> bool {
        self.name.is_empty() || self.asked_history.is_some()
    }

    /// Whether the core has told everything about the conversation it opened.
    pub fn settled(&self) -> bool {
        !self.starting() && !self.unsettled && self.settling.is_none()
    }

    /// Whether a line can go out now.
    pub fn accepts(&self) -> bool {
        !self.waiting() && self.stopping.is_none() && self.queue.is_empty()
    }

    pub fn question(&mut self) -> Option<&mut Question> {
        self.queue
            .front_mut()
            .filter(|q| q.sent.is_none() && self.stopping.is_none())
            .map(|q| &mut q.question)
    }

    pub fn answer(&mut self, key: KeyCode) -> Option<Request> {
        let allow = self.question()?.key(key)?;
        let id = self.id();
        let q = self.queue.front_mut()?;
        let refusal_reason = q
            .question
            .note()
            .map(|editor| editor.text())
            .filter(|text| !text.trim().is_empty())
            .map(str::to_owned);
        let request = Request::Decision {
            id,
            run: q.run.clone(),
            act: q.act,
            revision: q.revision,
            permission: q.permission.clone(),
            allow,
            refusal_reason,
        };
        if !request.fits_line() {
            q.question.too_large = true;
            return None;
        }
        q.sent = Some(id);
        Some(request)
    }

    /// Load the skill names for the menu, once.
    pub fn learn_skills(&mut self) -> Option<Request> {
        if self.skills.is_some() || self.waiting() {
            return None;
        }
        self.skills = Some(vec![]);
        let id = self.id();
        self.asked.push((id, Reply::Skills));
        Some(Request::Skills { id })
    }

    /// Whether the names of the skills are still on their way.
    pub fn learning_skills(&self) -> bool {
        self.asked.iter().any(|(_, reply)| *reply == Reply::Skills)
    }

    /// Change the model, the effort or both for the next request. Core alone
    /// decides, and its answer changes what the screen shows.
    pub fn change_model(
        &mut self,
        model: Option<String>,
        effort: Option<String>,
        provider: Option<String>,
    ) -> Option<Request> {
        if self.waiting() || self.stopping.is_some() || self.run.is_some() {
            return None;
        }
        let id = self.id();
        Some(Request::ChangeModel {
            id,
            model,
            effort,
            provider,
        })
    }

    /// The effort in use, by the name that asks for it.
    pub fn effort_now(&self) -> &str {
        self.effort.as_deref().unwrap_or("default")
    }

    /// Choose the effort for the next answers. It goes out once nothing runs.
    pub fn want_effort(&mut self, effort: &str) {
        let same = self.changing.is_none() && effort == self.effort_now();
        self.next_effort = (!same).then(|| effort.into());
    }

    /// Send it if the core can take it now.
    pub fn send_effort(&mut self) -> Option<Request> {
        if self.changing.is_some() {
            return None;
        }
        let effort = self.next_effort.clone()?;
        let request = self.change_model(None, Some(effort.clone()), None)?;
        self.changing = Some((request.id(), effort));
        Some(request)
    }

    /// Core took or refused a change. What was sent is not sent again, and a
    /// later choice still goes out.
    fn changed(&mut self, id: u64) {
        if let Some((_, sent)) = self.changing.take_if(|(asked, _)| *asked == id) {
            self.next_effort.take_if(|next| *next == sent);
        }
    }

    /// What the screen asks for by itself: the settings once, and the engines
    /// every few seconds while somebody looks at them.
    pub fn upkeep(&mut self, debug: bool) -> Option<Request> {
        if self.name.is_empty() || !matches!(self.close, Close::Idle) {
            return None;
        }
        if std::mem::take(&mut self.unsettled) {
            let id = self.id();
            self.settling = Some(id);
            self.asked.push((id, Reply::Quiet));
            return Some(Request::Status { id });
        }
        if let Some(request) = self.send_effort() {
            return Some(request);
        }
        if std::mem::take(&mut self.wants_models) {
            let id = self.id();
            self.asked.push((id, Reply::Models));
            return Some(Request::Models { id });
        }
        let every = if self.run.is_some() {
            LOOK_BUSY
        } else {
            LOOK_IDLE
        };
        let due = self.looked.is_none_or(|at| self.now >= at + every);
        if !debug || self.looking || !due {
            return None;
        }
        self.looking = true;
        self.looked = Some(self.now);
        let id = self.id();
        self.asked.push((id, Reply::Quiet));
        Some(Request::Debug { id })
    }

    fn begin(&mut self, run: String) {
        self.run = Some(run);
        self.unconfirmed = false;
        self.work = Some(Work::new(self.now));
        self.effort_hint = None;
        for worker in &mut self.workers {
            worker.earlier = true;
        }
    }

    /// End one worker, or every one that still runs. The oldest leave the board.
    fn worker_ended(&mut self, call: Option<&str>, session: Option<&str>, outcome: Outcome) {
        let ended = |w: &Worker| call.map_or(w.running(), |call| w.serves(call));
        let (mut over, mut rest): (Vec<_>, Vec<_>) = self.workers.drain(..).partition(ended);
        for worker in &mut over {
            worker.end(outcome, self.now);
            if let Some(session) = session {
                worker.known_as(session);
                // The same worker went on, so its earlier row says nothing new.
                rest.retain(|old| old.running() || old.id != worker.id);
            }
        }
        // The last to end stands last.
        rest.append(&mut over);
        let mut extra = rest.iter().filter(|w| !w.running()).count();
        rest.retain(|worker| {
            let drop = !worker.running() && extra > RECENT;
            extra -= usize::from(drop);
            !drop
        });
        self.workers = rest;
    }

    /// The active work, if the event belongs to it.
    fn doing(&mut self, run: &str) -> Option<&mut Work> {
        self.work
            .as_mut()
            .filter(|_| self.run.as_deref() == Some(run))
    }

    /// Remember how to show the answer to a request that was just made.
    pub fn show(&mut self, request: &Request, show: Reply) {
        self.asked.push((request.id(), show));
    }

    fn shown(&mut self, id: u64) -> Option<Reply> {
        let at = self.asked.iter().position(|(asked, _)| *asked == id)?;
        Some(self.asked.swap_remove(at).1)
    }

    fn whole(&mut self, event: &Event) {
        let mut text = Vec::new();
        // Writing to memory cannot fail.
        let _ = display(event, &mut text);
        self.log.notice(String::from_utf8_lossy(&text).trim_end());
    }

    /// A command read as in the line client. Core refuses a change while a run
    /// is active.
    pub fn workflow(&mut self, text: &str) -> Option<Request> {
        if self.waiting() || self.stopping.is_some() {
            return None;
        }
        let id = self.id();
        let slashless = || psys::lines::slashless(text, id).filter(|_| self.run.is_none());
        let request = psys::lines::door(text, id).or_else(slashless).map_or_else(
            // A pasted decision may span lines, which mean nothing in JSON.
            || psys::lines::command(&text.replace('\n', " "), id, self.run.as_deref()),
            Ok,
        );
        let request = request.map_err(|why| self.log.failure(why)).ok()?;
        self.outgoing(request)
    }

    /// Give the model a skill together with a message.
    pub fn use_skill(&mut self, skill: String, text: &str) -> Option<Request> {
        if !self.accepts() || self.run.is_some() {
            return None;
        }
        let text = Some(text.to_owned()).filter(|text| !text.trim().is_empty());
        let id = self.id();
        self.outgoing(Request::UseSkill {
            id,
            skill,
            text,
            speaker: None,
        })
    }

    fn outgoing(&mut self, request: Request) -> Option<Request> {
        if !request.fits_line() {
            self.log
                .notice("Message too large. Shorten it and try again.");
            return None;
        }
        if let Request::UseSkill {
            text: Some(text), ..
        } = &request
        {
            self.sending = Some(Sending {
                id: request.id(),
                text: text.clone(),
                when: None,
            });
            self.log.scroll = 0;
        }
        Some(request)
    }

    /// Whether work has to be stopped before the person can leave.
    pub fn busy(&self) -> bool {
        self.run.is_some() && !self.unconfirmed
    }

    pub fn request_close(&mut self, next: Next) -> Option<Request> {
        if self.busy() || self.stopping.is_some() || self.waiting() {
            return None;
        }
        let id = self.id();
        self.close = Close::Pending { id, next };
        Some(Request::Close { id })
    }

    pub fn stop_or_close(&mut self) -> Option<Request> {
        let Some(run) = self.run.clone() else {
            return self.request_close(Next::Exit);
        };
        if !matches!(self.close, Close::Idle) || self.stopping.is_some() || self.name.is_empty() {
            return None;
        }
        // A failed stop can bring the same question back on screen.
        if let Some(q) = self.queue.front_mut() {
            q.question.restart();
        }
        let id = self.id();
        self.stopping = Some(id);
        Some(Request::Stop { id, run })
    }

    /// `when` matters only while a run goes on.
    pub fn submit(&mut self, text: &str, when: When) -> Option<Request> {
        if !self.accepts() || text.trim().is_empty() {
            return None;
        }
        let id = self.id();
        let request = match &self.run {
            None => Request::Prompt {
                id,
                text: text.into(),
                files: Vec::new(),
                speaker: None,
            },
            Some(run) => Request::Words {
                id,
                run: run.clone(),
                text: text.into(),
                when,
                files: Vec::new(),
                speaker: None,
            },
        };
        if !request.fits_line() {
            self.log
                .notice("Message too large. Shorten it and try again.");
            return None;
        }
        self.sending = Some(Sending {
            id,
            text: text.into(),
            when: self.run.is_some().then_some(when),
        });
        self.log.scroll = 0;
        Some(request)
    }

    fn finish(&mut self, run: &str, answer: Option<String>) {
        self.log.finish(run, answer);
        self.queue.retain(|q| q.run != run);
        if self.run.as_deref() == Some(run) {
            self.run = None;
            self.stopping = None;
            self.unconfirmed = false;
            self.work = None;
            self.worker_ended(None, None, Outcome::Cut);
        }
        for unsent in self.queued.extract_if(.., |q| q.run == run) {
            self.log
                .notice(format!("Not sent, the work ended first: {}", unsent.text));
        }
        self.refresh = true;
    }

    fn status(&mut self, model: String, effort: Option<String>) {
        let state = match &self.run {
            Some(_) => "working",
            None => "idle",
        };
        let mode = if self.planning {
            "plan, only reads and lookups run"
        } else {
            "default"
        };
        let pair = |name: &str, value: &str| Entry::Pair(name.into(), value.into());
        let rows = vec![
            Entry::Title("Status".into()),
            pair("Session", &self.name),
            pair("State", state),
            pair("Mode", mode),
            pair("Model", &model),
            pair("Effort", effort.as_deref().unwrap_or("default")),
        ];
        self.log.sheet(rows);
    }

    pub fn receive(&mut self, event: Event) -> io::Result<Option<Request>> {
        if self.name.is_empty() && !matches!(event, Event::Ready { version: 1, .. }) {
            return Err(io::Error::other("Expected Psyche Core JSONL v1 ready."));
        }
        match event {
            Event::Ready {
                session, resumed, ..
            } => {
                if !self.name.is_empty() || session.is_empty() {
                    return Err(io::Error::other("Invalid session greeting."));
                }
                self.name = session;
                self.unsettled = true;
                if resumed {
                    let id = self.id();
                    self.asked_history = Some(id);
                    return Ok(Some(Request::History { id }));
                }
            }
            Event::History { id, messages, list } if self.asked_history == Some(id) => {
                self.asked_history = None;
                self.list = list;
                self.spoken |= !messages.is_empty();
                let mut history = Transcript::default();
                // What still waits is shown as waiting.
                let waits = |seq: Option<u64>| {
                    seq.is_some_and(|seq| {
                        let seq = seq.to_string();
                        self.queued.iter().any(|q| q.message == seq)
                    })
                };
                let mine = messages.iter().filter(|m| m.role == Role::User);
                let mine = mine.filter_map(|m| Some((m.seq?.to_string(), m.text.clone())));
                self.said = mine.collect();
                for message in messages.into_iter().filter(|m| !waits(m.seq)) {
                    match message.seq.filter(|_| message.role == Role::User) {
                        Some(seq) => history.queued(seq.to_string(), message.text),
                        None => history.message(message.role, message.text),
                    }
                }
                self.log.prepend(history);
            }
            Event::History { id, messages, .. } => {
                if self.shown(id).is_some() {
                    self.log.sheet(numbered(&messages));
                }
            }
            Event::SessionTitle { title } => {
                self.title = Some(title).filter(|title| !title.is_empty());
            }
            Event::Status {
                id,
                run,
                model,
                effort,
                provider,
                window,
                tally,
            } => {
                self.settling.take_if(|asked| *asked == id);
                if let Some(run) = run.filter(|_| self.run.is_none()) {
                    self.begin(run);
                }
                if model.is_some() {
                    self.model.clone_from(&model);
                    self.effort.clone_from(&effort);
                    self.provider = provider;
                    self.window = window;
                }
                // Usage can overtake the answer to `status`.
                if let Some(tally) = tally.filter(|t| t.through >= self.tally.through) {
                    self.tally = tally;
                }
                let model = model.unwrap_or_else(|| "unknown".into());
                if self.shown(id) == Some(Reply::Status) {
                    self.status(model, effort);
                }
            }
            Event::ModelChanged {
                model,
                effort,
                provider,
                window,
                id,
            } => {
                self.changed(id);
                self.effort_hint = None;
                let mut line = model_line(&model, effort.as_deref());
                let moved = provider.as_deref().filter(|_| self.provider != provider);
                if let Some(provider) = moved {
                    line = format!("{line} Provider: {}.", provider_title(provider));
                }
                self.log.notice(line);
                if self.provider != provider {
                    // The last list says which connection was in use before.
                    self.routes = None;
                }
                self.provider = provider;
                self.model = Some(model);
                self.effort = effort;
                self.window = window;
            }
            Event::Debug {
                id,
                advisory,
                moirai,
                pieria,
                cradle,
            } => {
                self.shown(id);
                self.looking = false;
                // Say it once. The board keeps it for as long as it lasts.
                let known = self.engines.as_ref().is_some_and(|e| e.advisory.is_some());
                if let Some(line) = advisory.as_ref().filter(|_| !known) {
                    self.log.notice(line);
                }
                self.engines = Some(Engines {
                    advisory,
                    moirai,
                    pieria,
                    cradle,
                });
            }
            Event::Models { id, routes } => {
                self.shown(id);
                self.routes = Some(routes);
            }
            Event::CompactPlanned { .. } => self.log.notice(COMPACT_LINE),
            Event::TaskEnded { task, outcome } => self.log.notice(task_line(&task, outcome)),
            Event::Shortened { .. } => self.log.notice("Earlier messages summarized."),
            Event::Advice {
                run,
                effort: Some(effort),
                ..
            } => {
                let other = self.run.as_ref().is_some_and(|now| *now != run);
                if !other && effort != self.effort_now() {
                    self.effort_hint = Some(effort);
                }
            }
            Event::Advice { text, .. } => self.log.notice(text),
            Event::PrivacyNotice { id, scope } => {
                // The composer contains the raw input. Never echo it into the transcript.
                self.sending.take_if(|sent| sent.id == id);
                self.log.notice(scope);
            }
            Event::ForgetQuestion {
                id,
                matches,
                proposed,
            } => {
                self.sending.take_if(|sent| sent.id == id);
                if let Some(seq) = proposed {
                    self.log.notice(format!(
                        "Matching messages {matches:?}. Forget the entire message {seq}, including attachments? Reply yes or no, or type 'Forget message NUMBER'."
                    ));
                } else {
                    self.log.notice(
                        "Nothing was removed. Which message? Check /history and use /forget SEQ.",
                    );
                }
            }
            Event::ForgetCancelled { id } => {
                self.sending.take_if(|sent| sent.id == id);
                self.log.notice("Cancelled. Nothing was removed.");
            }
            Event::Forgotten { id, seq, scope } => {
                self.sending.take_if(|sent| sent.id == id);
                let gone = seq.to_string();
                for (_, text) in self.said.extract_if(.., |(message, _)| *message == gone) {
                    self.history.forget(&text);
                }
                self.queued.retain(|q| q.message != gone);
                // Even a previous answer on screen can contain a quote.
                self.log = Transcript::default();
                self.list.clear();
                self.listing.clear();
                if let Some(work) = &mut self.work {
                    work.forgot();
                }
                self.log.notice(format!("Forgot message {seq}. {scope}"));
                let id = self.id();
                self.asked_history = Some(id);
                return Ok(Some(Request::History { id }));
            }
            Event::Accepted { id, run, message } => {
                self.spoken = true;
                let sent = self.sending.take_if(|sent| sent.id == id);
                // The run can end while the message is on its way. Then it opens another.
                let joined = self.run.as_ref() == Some(&run);
                if let Some(Sending { text, when, .. }) = sent {
                    self.said.push((message.clone(), text.clone()));
                    match when.filter(|_| joined) {
                        Some(When::Interrupt) => self.log.steer(&run, message, text),
                        Some(When::Follow) => self.queued.push(Queued {
                            run: run.clone(),
                            message,
                            text,
                        }),
                        None => self.log.message(Role::User, text),
                    }
                }
                if !joined {
                    self.queue.clear();
                    self.stopping = None;
                    self.begin(run);
                }
            }
            Event::Placed { run, message, .. } => {
                self.log.settle(&run, &message);
                if let Some(at) = self.queued.iter().position(|q| q.message == message) {
                    let text = self.queued.remove(at).text;
                    self.log.queued(message, text);
                }
                if let Some(work) = self.doing(&run) {
                    work.redirected();
                }
            }
            Event::Text { run, text } => {
                self.log.chunk(&run, &text);
                if let Some(work) = self.doing(&run) {
                    work.wrote();
                }
            }
            Event::Progress { run, text, .. } => {
                self.log.progress(&run, &text);
                if let Some(work) = self.doing(&run) {
                    work.noted();
                }
            }
            Event::ToolStarted {
                run,
                call,
                tool,
                about,
                list,
                ..
            } => {
                self.log.tool(&run, &call, &tool, None);
                self.listing.extend(list.map(|list| (call.clone(), list)));
                if let Some(work) = self.doing(&run) {
                    work.started(&call, &tool, about);
                }
            }
            Event::ToolProgress {
                run,
                call,
                lines,
                quiet,
            } => {
                let now = self.now;
                if let Some(work) = self.doing(&run) {
                    work.printed(&call, lines, quiet, now);
                }
            }
            Event::ToolEnded {
                run,
                call,
                tool,
                outcome,
                ..
            } => {
                self.log.tool(&run, &call, &tool, Some(outcome));
                if let Some(at) = self.listing.iter().position(|(own, _)| *own == call) {
                    let (_, list) = self.listing.swap_remove(at);
                    // Core keeps the earlier list if it refuses this one.
                    if outcome == Outcome::Done {
                        self.list = list;
                    }
                }
                let now = self.now;
                if let Some(work) = self.doing(&run) {
                    work.ended(&call, outcome, now);
                }
            }
            Event::ChildStarted {
                run,
                call,
                name,
                task,
                model,
                ..
            } => {
                if self.doing(&run).is_some() {
                    let mut worker = Worker::new(call, name, task, self.now);
                    worker.model = model;
                    self.workers.push(worker);
                }
            }
            Event::ChildActivity { run, call, tool } => {
                if self.doing(&run).is_some()
                    && let Some(worker) = self.workers.iter_mut().find(|w| w.serves(&call))
                {
                    worker.uses(tool);
                }
            }
            Event::ChildEnded {
                run,
                call,
                session,
                outcome,
                ..
            } => {
                if self.doing(&run).is_some() {
                    self.worker_ended(Some(&call), session.as_deref(), outcome);
                }
            }
            Event::Permission {
                run,
                act,
                revision,
                permission,
                tool,
                arguments,
                reason,
                reversible,
                ..
            } => {
                if self.run.is_none() {
                    self.begin(run.clone());
                }
                if self.run.as_ref() == Some(&run) {
                    let pending = Pending {
                        run,
                        act,
                        revision,
                        permission,
                        sent: None,
                        question: Question::new(&tool, &arguments, reason, reversible),
                    };
                    if let Some(old) = self.queue.iter_mut().find(|q| q.act == act) {
                        if revision >= old.revision {
                            *old = pending;
                        }
                    } else {
                        self.queue.push_back(pending);
                    }
                }
            }
            Event::PermissionClosed {
                run,
                act,
                revision,
                permission,
                ..
            } => {
                self.queue.retain(|q| {
                    !(q.run == run
                        && q.act == act
                        && q.revision == revision
                        && q.permission == permission)
                });
            }
            Event::Decision {
                id,
                taken,
                refusal_reason,
            } => {
                self.queue.retain(|q| q.sent != Some(id));
                if !taken {
                    self.log.notice("Decision arrived too late.");
                } else if refusal_reason.is_some() {
                    self.log.notice("Refusal reason received.");
                }
            }
            Event::Retrying {
                run,
                after_ms,
                reason,
            } => {
                self.log.restart(&run);
                self.log
                    .notice(format!("Retry in {after_ms} ms ({reason})"));
            }
            Event::Usage { .. } => self.tally.add(&event),
            Event::StillRunning { id, run, .. } => {
                // The core has answered this stop. Another one may follow it.
                self.stopping.take_if(|stop| *stop == id);
                if self.run.as_ref() == Some(&run) {
                    self.unconfirmed = true;
                    self.log.notice(
                        "Stop unconfirmed. Tools may still be running. Ctrl+C tries again and /exit leaves.",
                    );
                }
            }
            Event::Answered { before, text, .. } => self.log.answered(&before, text),
            Event::Done { run, answer, .. } => self.finish(&run, Some(answer)),
            Event::Stopped { run, .. } => {
                self.finish(&run, None);
                self.log.notice("Stopped");
            }
            Event::Error {
                run,
                id,
                cause,
                code,
            } => {
                if let Some(run) = run {
                    self.finish(&run, None);
                }
                if code == "module_unavailable" {
                    self.fatal = Some(cause.clone());
                }
                if let Some(id) = id {
                    self.settling.take_if(|asked| *asked == id);
                    self.changed(id);
                    if self.asked_history == Some(id) {
                        self.asked_history = None;
                    }
                    if self.stopping == Some(id) {
                        self.stopping = None;
                    }
                    match self.shown(id) {
                        Some(Reply::Skills) => {
                            // The menu asks again. `/skills` shows why it fails.
                            self.skills = None;
                            return Ok(None);
                        }
                        Some(Reply::Models) => {
                            // The model in use and a typed name still work.
                            self.routes.get_or_insert_default();
                            return Ok(None);
                        }
                        Some(Reply::Quiet) => {
                            self.looking = false;
                            return Ok(None);
                        }
                        _ => (),
                    }
                    self.sending.take_if(|sent| sent.id == id);
                    self.queue.retain(|q| q.sent != Some(id));
                    if matches!(self.close, Close::Pending { id: pending, .. } if pending == id) {
                        self.close = Close::Idle;
                    }
                }
                self.log.failure(cause);
            }
            Event::Mode { mode, .. } => {
                self.planning = mode == WorkMode::Plan;
                self.log.notice(mode_line(mode));
            }
            Event::Skills {
                id,
                skills,
                skipped,
                left_out,
            } => {
                if self.shown(id) != Some(Reply::Skills) {
                    for line in skill_lines(&skills, skipped, &left_out) {
                        self.log.notice(line);
                    }
                }
                self.skills = Some(skills);
            }
            Event::SkillAdded { skill, project, .. } => {
                self.log.notice(skill_added(&skill, project));
            }
            Event::Map { text, .. } | Event::Goal { text, .. } => self.log.notice(text),
            Event::Contacts { id, .. }
            | Event::Rules { id, .. }
            | Event::Undecided { id, .. }
            | Event::Spaces { id, .. }
                if self.asked.iter().any(|(asked, _)| *asked == id) =>
            {
                self.shown(id);
                self.whole(&event);
            }
            Event::DecisionQuestion { .. } => self.whole(&event),
            Event::Contacts { preference, .. } => {
                if preference != psys::protocol::ContactPreference::Open {
                    self.log
                        .notice("Check-ins are off. Waiting ones are cancelled.");
                }
            }
            Event::CheckIn { agent, text } => self.log.notice(format!("{agent}: {text}")),
            Event::PromiseBooked {
                due_ms,
                text,
                arrives,
                ..
            } => {
                for line in psys::lines::booked_lines(due_ms, &text, arrives) {
                    self.log.notice(line);
                }
            }
            Event::PromiseStarted { text, .. } => {
                self.log.notice(psys::lines::started_line(&text));
            }
            Event::Report { agent, text, .. } => {
                self.log.notice(format!("Report from {agent}: {text}"));
            }
            Event::Closed { id } => {
                if let Close::Pending { id: pending, next } = &mut self.close
                    && *pending == id
                {
                    self.close = Close::Confirmed(next.clone());
                }
            }
            _ => (),
        }
        Ok(None)
    }
}

/// One row per message, enough to choose a number for `/forget`.
fn numbered(messages: &[VisibleMessage]) -> Vec<Entry> {
    const MAX: usize = 200;
    if messages.is_empty() {
        return vec![Entry::Text("No messages yet.".into())];
    }
    let mut rows = vec![Entry::Title("Messages".into())];
    for message in messages {
        let who = match message.role {
            Role::User => "you",
            Role::Assistant => "answer",
        };
        let text = message.text.split_whitespace();
        let mut text = text.collect::<Vec<_>>().join(" ");
        if let Some((end, _)) = text.char_indices().nth(MAX) {
            text.truncate(end);
            text.push_str("...");
        }
        let number = message
            .seq
            .map_or_else(String::new, |seq| format!("{seq}  "));
        rows.push(Entry::Pair(format!("{number}{who}"), text));
    }
    rows.push(Entry::Text(
        "Withdraw one of yours with /forget and its number.".into(),
    ));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::plain;
    use crossterm::event::KeyCode::*;
    use serde_json::{Value, json};

    fn receive(s: &mut Session, data: Value) -> Option<Request> {
        s.receive(serde_json::from_value(data).unwrap()).unwrap()
    }

    fn started() -> Session {
        let mut s = Session::default();
        assert!(s.submit("hello", When::Follow).is_none());
        receive(
            &mut s,
            json!({"type":"ready", "version":1, "session":"s", "resumed":false}),
        );
        assert!(matches!(
            s.submit("hello", When::Follow),
            Some(Request::Prompt { id: 1, .. })
        ));
        receive(
            &mut s,
            json!({"type":"accepted","id":1,"run":"r","message":"m"}),
        );
        s
    }

    fn ask(s: &mut Session, act: u64, revision: u64) {
        receive(
            s,
            json!({"type":"permission","run":"r","seq":5,"proposed":2,
            "act":act,"revision":revision,"permission":format!("p{revision}"),
            "call":"c","tool":"shell","arguments":"echo safe","reason":"permission"}),
        );
    }

    #[test]
    fn a_note_commits_only_a_refusal_and_never_carries_to_another_revision() {
        let mut s = started();
        ask(&mut s, 1, 1);
        s.question().unwrap().rows(60, 8);
        s.answer(Tab);
        s.answer(Char('r'));
        for c in "  keep this! ".chars() {
            assert!(s.answer(Char(c)).is_none());
        }
        s.answer(Backspace);
        s.answer(Tab);
        assert_eq!(
            serde_json::to_value(s.answer(Enter).unwrap()).unwrap(),
            json!({"type":"decision","id":2,"run":"r","act":1,"revision":1,
                   "permission":"p1","allow":false,"refusal_reason":"  keep this!"})
        );
        ask(&mut s, 1, 2);
        s.question().unwrap().rows(60, 8);
        s.answer(Char('r'));
        s.answer(Char('x'));
        ask(&mut s, 1, 3);
        s.question().unwrap().rows(60, 8);
        assert!(matches!(
            s.answer(Enter),
            Some(Request::Decision {
                allow: false,
                refusal_reason: None,
                revision: 3,
                ..
            })
        ));
    }

    #[test]
    fn pasted_controls_are_inert_and_escape_discards_even_an_oversized_note() {
        let mut s = started();
        ask(&mut s, 1, 1);
        let q = s.question().unwrap();
        q.rows(60, 8);
        q.key(Char('r'));
        assert!(!q.fresh(48, 6), "a resize must not suppress note input");
        q.rows(48, 6);
        q.note().unwrap().insert("line\n\x1b]52;copy\x07\u{202e}");
        let rows = plain(&q.rows(60, 8));
        assert!(
            rows.iter()
                .all(|row| !row.contains(char::is_control) && !row.contains('\u{202e}'))
        );
        assert!(rows.join("").contains("copy"));
        q.note().unwrap().insert(&"\"".repeat(524288));
        assert!(s.answer(Enter).is_none());
        let rows = plain(&s.question().unwrap().rows(60, 8));
        assert!(rows.concat().contains("Too large"));
        assert!(matches!(
            s.answer(Esc),
            Some(Request::Decision {
                allow: false,
                refusal_reason: None,
                ..
            })
        ));
    }

    #[test]
    fn the_whole_inverse_edit_and_raw_arguments_must_be_seen_before_allow() {
        let mut s = started();
        let args = json!({"path":"notes\u{1b}.txt","edits":[
            {"oldText":"first\nline","newText":""},
            {"oldText":"last\u{202e}","newText":"restored"}
        ]})
        .to_string();
        receive(
            &mut s,
            json!({"type":"permission","run":"r","seq":5,"proposed":2,
            "act":1,"revision":2,"permission":"p","call":"c","tool":"edit",
            "arguments":args,"reason":"permission"}),
        );
        let q = s.question().unwrap();
        // Join the wrapped lines without the panel's margins.
        let body = |page: &[String]| page[1..4].iter().map(|row| row.trim()).collect::<String>();
        let page = plain(&q.rows(50, 6));
        assert!(page[4].contains("locked"));
        q.key(Tab);
        assert_eq!(q.key(Enter), Some(false));
        let mut text = body(&page);
        for _ in 0..12 {
            q.key(PageDown);
            let page = plain(&q.rows(50, 6));
            text.push_str(&body(&page));
            if !page[4].contains("locked") {
                break;
            }
        }
        assert!(text.contains(r#"File: "notes\u001b.txt""#), "{text}");
        assert!(text.contains(r#"Lose: "first\nline"Replace with: """#));
        assert!(text.contains(r#"Lose: "last\u{202e}"Replace with: "restored""#));
        assert!(!text.contains(['\x1b', '\u{202e}']));
        assert_eq!(q.key(Enter), Some(false));
        assert_eq!(q.key(Tab), None);
        assert_eq!(q.key(Enter), Some(true));
    }

    #[test]
    fn the_core_decides_reversibility_and_enter_alone_always_refuses() {
        for (field, heading, note) in [
            (
                Some(true),
                "Permission for one reversible action",
                "Reversible. ",
            ),
            (
                Some(false),
                "Permission for one irreversible action",
                "Irreversible. ",
            ),
            // An older core says nothing. The tool name must not fill the gap.
            (
                None,
                "Permission for one irreversible action",
                "Irreversible. ",
            ),
        ] {
            let mut s = started();
            let mut event = json!({"type":"permission","run":"r","seq":5,"proposed":2,
                "act":1,"revision":1,"permission":"p1","call":"c","tool":"edit",
                "arguments":r#"{"path":"f","edits":[{"oldText":"a","newText":"b"}]}"#,
                "reason":"permission"});
            if let Some(value) = field {
                event["reversible"] = value.into();
            }
            receive(&mut s, event);
            let q = s.question().unwrap();
            // The heading still fits at the narrowest width that permits review.
            assert_eq!(q.rows(38, 8)[0].text().trim(), heading);
            let rows = plain(&q.rows(80, 12));
            assert!(rows[1].trim().starts_with(note), "{field:?}: {rows:?}");
            assert!(rows[rows.len() - 2].starts_with("  \u{276f} Refuse "));
            assert!(matches!(
                s.answer(Enter),
                Some(Request::Decision { allow: false, .. })
            ));
        }
    }

    #[test]
    fn a_replayed_retry_warns_about_duplicates_and_defaults_to_refusal() {
        // Reconnect with only the outstanding question, without the first card.
        for (reason, choice) in [
            ("retry_permission", "Allow once"),
            ("unknown", "Review retry"),
        ] {
            let mut s = Session::default();
            receive(
                &mut s,
                json!({"type":"ready","version":1,"session":"old","resumed":true}),
            );
            receive(&mut s, json!({"type":"history","id":1,"messages":[]}));
            receive(
                &mut s,
                json!({"type":"permission","run":"r","seq":8,"proposed":2,
                "act":1,"revision":2,"permission":"p2","call":"c","tool":"send",
                "arguments":"draft","reason":reason}),
            );
            let rows = plain(&s.question().unwrap().rows(38, 6));
            assert!(rows[0].contains("repeat"), "{reason}: {rows:?}");
            assert!(rows[rows.len() - 2].contains(choice));
            assert!(matches!(
                s.answer(Enter),
                Some(Request::Decision {
                    allow: false,
                    revision: 2,
                    ..
                })
            ));
        }
    }

    #[test]
    fn a_change_restarts_review_and_a_late_close_cannot_answer_the_new_question() {
        let mut s = started();
        ask(&mut s, 1, 1);
        s.question().unwrap().rows(50, 8);
        s.answer(Tab);
        ask(&mut s, 2, 1);
        ask(&mut s, 1, 2);
        receive(
            &mut s,
            json!({"type":"permission_closed","seq":6,"run":"r","act":1,"revision":1,"permission":"p1"}),
        );
        assert!(s.answer(Enter).is_none());
        s.question().unwrap().rows(50, 8);
        assert_eq!(
            serde_json::to_value(s.answer(Enter).unwrap()).unwrap(),
            json!({"type":"decision","id":2,"run":"r","act":1,"revision":2,"permission":"p2","allow":false})
        );
        assert!(s.answer(Enter).is_none());
        receive(&mut s, json!({"type":"decision","id":2,"taken":false}));
        assert!(s.answer(Tab).is_none());
        s.question().unwrap().rows(50, 8);
        s.answer(Tab);
        assert!(matches!(
            s.answer(Enter),
            Some(Request::Decision {
                id: 3,
                act: 2,
                allow: true,
                ..
            })
        ));
    }

    #[test]
    fn a_stop_is_only_a_request_until_the_matching_terminal_event() {
        let mut s = started();
        assert!(matches!(
            s.stop_or_close(),
            Some(Request::Stop { id: 2, .. })
        ));
        receive(
            &mut s,
            json!({"type":"still_running","run":"r","id":2,"calls":["c"]}),
        );
        receive(
            &mut s,
            json!({"type":"done","run":"other","seq":4,"answer":"late"}),
        );
        assert_eq!(s.run.as_deref(), Some("r"));
        receive(&mut s, json!({"type":"stopped","run":"r","seq":5}));
        assert!(matches!(s.stop_or_close(), Some(Request::Close { id: 3 })));
    }

    #[test]
    fn an_unconfirmed_stop_leaves_the_person_in_control() {
        let mut s = started();
        assert!(matches!(
            s.stop_or_close(),
            Some(Request::Stop { id: 2, .. })
        ));
        assert!(!s.accepts() && s.stop_or_close().is_none());
        // The answer to another stop says nothing about this one.
        receive(
            &mut s,
            json!({"type":"still_running","run":"r","id":9,"calls":[]}),
        );
        assert_eq!(s.stopping, Some(2));
        receive(
            &mut s,
            json!({"type":"still_running","run":"r","id":2,"calls":["c"]}),
        );
        assert!(matches!(
            s.submit("wait for it", When::Follow),
            Some(Request::Words { id: 3, .. })
        ));
        receive(
            &mut s,
            json!({"type":"accepted","id":3,"run":"r","message":"m2"}),
        );
        assert!(matches!(
            s.stop_or_close(),
            Some(Request::Stop { id: 4, .. })
        ));
        assert!(
            s.request_close(Next::Exit).is_none(),
            "a stop is on its way"
        );
        receive(
            &mut s,
            json!({"type":"still_running","run":"r","id":4,"calls":["c"]}),
        );
        assert!(matches!(
            s.request_close(Next::Exit),
            Some(Request::Close { id: 5 })
        ));
    }

    #[test]
    fn a_forget_question_releases_input_and_success_replaces_the_cached_transcript() {
        let mut session = started();
        assert!(
            session
                .submit("Forget the message about the greeting", When::Follow)
                .is_some()
        );
        receive(
            &mut session,
            json!({"type":"forget_question","id":2,"matches":[2,4],"proposed":4}),
        );
        assert!(
            plain(&session.log.view(100, 6))
                .join(" ")
                .contains("[2, 4]")
        );
        assert!(session.submit("yes", When::Follow).is_some());
        receive(&mut session, json!({"type":"status","id":0,"run":"r"}));
        receive(
            &mut session,
            json!({"type":"tool_started","seq":5,"run":"r","call":"c","tool":"read","about":"hello.txt"}),
        );
        let phrase = |session: &Session| session.work.as_ref().unwrap().phrase(session.now);
        assert_eq!(phrase(&session), "Reading hello.txt");
        let request = receive(
            &mut session,
            json!({"type":"forgotten","id":3,"seq":4,"scope":"Linked records withdrawn."}),
        );
        assert_eq!(request, Some(Request::History { id: 4 }));
        assert_eq!(phrase(&session), "Inspecting files");
        receive(
            &mut session,
            json!({"type":"history","id":4,"messages":[{"role":"user","seq":2,"text":"kept"}]}),
        );
        let shown = plain(&session.log.view(100, 6)).join(" ");
        assert!(shown.contains("kept") && shown.contains("Forgot message 4"));
        assert!(!shown.contains("hello"));
        assert!(session.submit("Continue", When::Follow).is_some());
    }

    #[test]
    fn resume_uses_only_visible_history_and_keeps_live_activity() {
        let mut s = Session::default();
        let request = receive(
            &mut s,
            json!({"type":"ready","version":1,"session":"old","resumed":true}),
        );
        assert_eq!(request, Some(Request::History { id: 1 }));
        receive(&mut s, json!({"type":"status","id":0,"run":"r"}));
        receive(&mut s, json!({"type":"text","run":"r","text":"new"}));
        receive(
            &mut s,
            json!({"type":"history","id":1,"messages":[{"role":"user","seq":2,"text":"old"}]}),
        );
        assert_eq!(s.log.view(40, 5), ["", "( old", "", "new"]);
        assert_eq!(
            s.submit("next", When::Interrupt),
            Some(Request::Words {
                id: 2,
                run: "r".into(),
                when: When::Interrupt,
                text: "next".into(),
                files: Vec::new(),
                speaker: None,
            })
        );
    }

    #[test]
    fn escaped_json_size_includes_the_request_envelope() {
        let mut s = started();
        assert!(s.submit(&"\"".repeat(524288), When::Follow).is_none());
        assert!(matches!(
            s.submit("more", When::Follow),
            Some(Request::Words {
                when: When::Follow,
                ..
            })
        ));
    }

    #[test]
    fn a_rejected_stop_cannot_restore_a_previously_selected_allow() {
        let mut s = started();
        ask(&mut s, 1, 1);
        s.question().unwrap().rows(50, 8);
        s.answer(Tab);
        let stop = s.stop_or_close().unwrap();
        receive(
            &mut s,
            json!({"type":"error","id":stop.id(),"run":null,"code":"invalid","cause":"Stop failed."}),
        );
        assert!(s.question().unwrap().fresh(50, 8));
        assert!(s.answer(Enter).is_none());
        s.question().unwrap().rows(50, 8);
        assert!(matches!(
            s.answer(Enter),
            Some(Request::Decision { allow: false, .. })
        ));
    }
}
