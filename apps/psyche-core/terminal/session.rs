// SPDX-License-Identifier: AGPL-3.0-only
//! One RPC process serves one session. Only the core can accept messages or decisions.
use crate::{
    approval::Question,
    transcript::{Entry, Transcript},
};
use crossterm::event::KeyCode;
use psys::lines::{COMPACT_LINE, display, mode_line, model_line, skill_added, skill_lines};
use psys::protocol::{Event, Request, Role, SkillView, VisibleMessage, When, WorkMode};
use std::{collections::VecDeque, io};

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
    Model,
    History,
    /// In the words of the line client.
    Whole,
    /// Keep the list of skills for the menu and print nothing.
    Skills,
}

#[derive(Default)]
pub struct Session {
    pub log: Transcript,
    pub name: String,
    pub usage: String,
    pub run: Option<String>,
    pub stopping: Option<u64>,
    pub close: Close,
    pub refresh: bool,
    /// Core holds the mode. This only shows it.
    pub planning: bool,
    /// For the menu. `None` until it first needs them.
    pub skills: Option<Vec<SkillView>>,
    /// Whether anyone spoke, so there is something to return to.
    pub spoken: bool,
    asked: Vec<(u64, Reply)>,
    history: Option<u64>,
    sending: Option<(u64, String)>,
    next: u64,
    queue: VecDeque<Pending>,
}

impl Session {
    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    pub fn waiting(&self) -> bool {
        self.name.is_empty()
            || self.history.is_some()
            || self.sending.is_some()
            || !matches!(self.close, Close::Idle)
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
        let request = psys::lines::door(text, id).map_or_else(
            // A pasted decision may span lines, which mean nothing in JSON.
            || psys::lines::command(&text.replace('\n', " "), id, self.run.as_deref()),
            Ok,
        );
        let request = request.map_err(|why| self.log.failure(why)).ok()?;
        if !request.fits_line() {
            self.log
                .notice("Message too large. Shorten it and try again.");
            return None;
        }
        if let Request::UseSkill {
            text: Some(text), ..
        } = &request
        {
            self.sending = Some((id, text.clone()));
            self.log.scroll = 0;
        }
        Some(request)
    }

    pub fn request_close(&mut self, next: Next) -> Option<Request> {
        if self.run.is_some() || self.stopping.is_some() || self.waiting() {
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

    pub fn submit(&mut self, text: &str, interrupt: bool) -> Option<Request> {
        if self.waiting()
            || self.stopping.is_some()
            || !self.queue.is_empty()
            || text.trim().is_empty()
        {
            return None;
        }
        let id = self.id();
        let request = match &self.run {
            None => Request::Prompt {
                id,
                text: text.into(),
            },
            Some(run) => Request::Words {
                id,
                run: run.clone(),
                text: text.into(),
                when: if interrupt {
                    When::Interrupt
                } else {
                    When::Follow
                },
            },
        };
        if !request.fits_line() {
            self.log
                .notice("Message too large. Shorten it and try again.");
            return None;
        }
        self.sending = Some((id, text.into()));
        self.log.scroll = 0;
        Some(request)
    }

    fn finish(&mut self, run: &str, answer: Option<String>) {
        self.log.finish(run, answer);
        self.queue.retain(|q| q.run != run);
        if self.run.as_deref() == Some(run) {
            self.run = None;
            self.stopping = None;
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
                if resumed {
                    let id = self.id();
                    self.history = Some(id);
                    return Ok(Some(Request::History { id }));
                }
            }
            Event::History { id, messages } if self.history == Some(id) => {
                self.history = None;
                self.spoken |= !messages.is_empty();
                let mut history = Transcript::default();
                for message in messages {
                    history.message(message.role, message.text);
                }
                self.log.prepend(history);
            }
            Event::History { id, messages } => {
                if self.shown(id).is_some() {
                    self.log.sheet(numbered(&messages));
                }
            }
            Event::Status {
                id,
                run,
                model,
                effort,
            } => {
                if let Some(run) = run {
                    self.run.get_or_insert(run);
                }
                let model = model.unwrap_or_else(|| "unknown".into());
                match self.shown(id) {
                    Some(Reply::Status) => self.status(model, effort),
                    Some(_) => self.log.notice(format!(
                        "{} Change them with /model NAME and /effort LEVEL.",
                        model_line(&model, effort.as_deref())
                    )),
                    None => (),
                }
            }
            Event::ModelChanged { model, effort, .. } => {
                self.log.notice(model_line(&model, effort.as_deref()));
                self.usage = format!("{model}  -- tokens");
            }
            Event::CompactPlanned { .. } => self.log.notice(COMPACT_LINE),
            Event::Shortened { .. } => self.log.notice("Earlier messages summarized."),
            Event::PrivacyNotice { id, scope } => {
                // The composer contains the raw input. Never echo it into the transcript.
                self.sending.take_if(|(n, _)| *n == id);
                self.log.notice(scope);
            }
            Event::ForgetQuestion {
                id,
                matches,
                proposed,
            } => {
                self.sending.take_if(|(n, _)| *n == id);
                if let Some(seq) = proposed {
                    self.log.notice(format!(
                        "Matching messages {matches:?}. Forget the entire message {seq}, including attachments? Reply yes or no, or type 'Forget message NUMBER'."
                    ));
                } else {
                    self.log
                        .notice("No message selected. Try a more specific description.");
                }
            }
            Event::ForgetCancelled { id } => {
                self.sending.take_if(|(n, _)| *n == id);
                self.log.notice("Cancelled. Nothing was removed.");
            }
            Event::Forgotten { id, seq, scope } => {
                self.sending.take_if(|(n, _)| *n == id);
                // Even a previous answer on screen can contain a quote.
                self.log = Transcript::default();
                self.log.notice(format!("Forgot message {seq}. {scope}"));
                let id = self.id();
                self.history = Some(id);
                return Ok(Some(Request::History { id }));
            }
            Event::Accepted { id, run, .. } => {
                self.spoken = true;
                if let Some((_, text)) = self.sending.take_if(|(n, _)| *n == id) {
                    self.log.message(Role::User, text);
                }
                if self.run.as_ref() != Some(&run) {
                    self.queue.clear();
                    self.stopping = None;
                    self.run = Some(run);
                }
            }
            Event::Text { run, text } => self.log.chunk(&run, &text),
            Event::ToolStarted {
                run, call, tool, ..
            } => self.log.tool(&run, &call, &tool, None),
            Event::ToolEnded {
                run,
                call,
                tool,
                outcome,
                ..
            } => self.log.tool(&run, &call, &tool, Some(outcome)),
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
                if self.run.get_or_insert_with(|| run.clone()) == &run {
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
                after_ms, reason, ..
            } => self
                .log
                .notice(format!("Retry in {after_ms} ms ({reason})")),
            Event::Usage {
                model,
                used,
                plain,
                read,
                written,
                output,
                rejected,
                ..
            } if !rejected => {
                let tokens = [plain, read, written, output]
                    .into_iter()
                    .flatten()
                    .reduce(u64::saturating_add);
                self.usage = format!(
                    "{}  {} tokens",
                    used.unwrap_or(model),
                    tokens.map_or_else(|| "?".into(), |n| n.to_string())
                );
            }
            Event::StillRunning { run, .. } => {
                if self.run.as_ref() == Some(&run) {
                    self.log
                        .notice("Stop unconfirmed. Tools may still be running.");
                }
            }
            Event::Done { run, answer, .. } => self.finish(&run, Some(answer)),
            Event::Stopped { run, .. } => {
                self.finish(&run, None);
                self.log.notice("Stopped");
            }
            Event::Error { run, id, cause, .. } => {
                if let Some(run) = run {
                    self.finish(&run, None);
                }
                if let Some(id) = id {
                    if self.history == Some(id) {
                        self.history = None;
                    }
                    if self.stopping == Some(id) {
                        self.stopping = None;
                    }
                    if self.shown(id) == Some(Reply::Skills) {
                        // The menu asks again. `/skills` shows why it fails.
                        self.skills = None;
                        return Ok(None);
                    }
                    self.sending.take_if(|(n, _)| *n == id);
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
            } => {
                if self.shown(id) != Some(Reply::Skills) {
                    for line in skill_lines(&skills, skipped) {
                        self.log.notice(line);
                    }
                }
                self.skills = Some(skills);
            }
            Event::SkillAdded { skill, project, .. } => {
                self.log.notice(skill_added(&skill, project));
            }
            Event::Map { text, .. } => self.log.notice(text),
            Event::Contacts { id, .. } | Event::Rules { id, .. } | Event::Undecided { id, .. }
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
        assert!(s.submit("hello", false).is_none());
        receive(
            &mut s,
            json!({"type":"ready", "version":1, "session":"s", "resumed":false}),
        );
        assert!(matches!(
            s.submit("hello", false),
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
        assert!(s.submit("new", false).is_none());
        assert_eq!(s.run.as_deref(), Some("r"));
        receive(&mut s, json!({"type":"stopped","run":"r","seq":5}));
        assert!(matches!(s.stop_or_close(), Some(Request::Close { id: 3 })));
    }

    #[test]
    fn a_forget_question_releases_input_and_success_replaces_the_cached_transcript() {
        let mut session = started();
        assert!(session.submit("Forget the greeting", false).is_some());
        receive(
            &mut session,
            json!({"type":"forget_question","id":2,"matches":[2,4],"proposed":4}),
        );
        assert!(
            plain(&session.log.view(100, 6))
                .join(" ")
                .contains("[2, 4]")
        );
        assert!(session.submit("yes", false).is_some());
        let request = receive(
            &mut session,
            json!({"type":"forgotten","id":3,"seq":4,"scope":"Linked records withdrawn."}),
        );
        assert_eq!(request, Some(Request::History { id: 4 }));
        receive(
            &mut session,
            json!({"type":"history","id":4,"messages":[{"role":"user","seq":2,"text":"kept"}]}),
        );
        let shown = plain(&session.log.view(100, 6)).join(" ");
        assert!(shown.contains("kept") && shown.contains("Forgot message 4"));
        assert!(!shown.contains("hello"));
        assert!(session.submit("Continue", false).is_some());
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
            s.submit("next", true),
            Some(Request::Words {
                id: 2,
                run: "r".into(),
                when: When::Interrupt,
                text: "next".into()
            })
        );
    }

    #[test]
    fn escaped_json_size_includes_the_request_envelope() {
        let mut s = started();
        assert!(s.submit(&"\"".repeat(524288), false).is_none());
        assert!(matches!(
            s.submit("more", false),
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
