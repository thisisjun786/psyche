// SPDX-License-Identifier: AGPL-3.0-only
//! Everything sent to one chat, in order. A lost receipt never repeats a send.
use super::{
    Gateway,
    api::{Backoff, Bot, Error},
    channel::Channel,
    route::Scope,
    text,
};
use psys_backend::{
    channel::{Outbound, Sends},
    delivery::Sent,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::mpsc::UnboundedReceiver, time::Instant};

/// Telegram allows about one message per second in a chat.
const EDIT_EVERY: Duration = Duration::from_millis(1500);
/// The typing sign fades after five seconds.
const TYPING_EVERY: Duration = Duration::from_millis(4500);
/// Leaves room for the outcome below a question.
const QUESTION: usize = text::LIMIT - 96;

pub enum Out {
    /// Someone addressed this chat. Report an earlier unknown outcome once.
    Contact,
    /// Markdown from the model or the gateway.
    Say(String),
    /// An answer to say aloud. What speech cannot carry comes as text.
    Speak(String),
    /// Exactly this text, without a sound.
    Note(String),
    /// Replace the text of the one progress message, or remove it.
    Progress(Option<String>),
    Typing(bool),
    Ask(Question),
    /// Show the outcome in place of the buttons.
    Settle {
        token: String,
        outcome: String,
    },
}

pub struct Question {
    pub token: String,
    pub text: String,
    /// The whole action, if the text shows only a part.
    pub file: Option<String>,
    pub allow: &'static str,
    pub deny: &'static str,
}

/// More than this takes minutes to hear, and longer to find something in.
const SPOKEN: usize = 3000;

struct Outbox {
    gateway: Arc<Gateway>,
    bot: Arc<Bot>,
    scope: Scope,
    /// The message with the buttons of each open question.
    questions: HashMap<String, (i64, String)>,
    bubble: Option<(i64, String)>,
    wanted: Option<String>,
    next_edit: Instant,
    /// No message ID to edit. Wait for the next run instead of creating a duplicate.
    progress_unknown: bool,
}

fn with(mut place: Value, more: Value) -> Value {
    if let (Some(place), Value::Object(more)) = (place.as_object_mut(), more) {
        place.extend(more);
    }
    place
}

pub async fn run(gateway: Arc<Gateway>, scope: Scope, mut queue: UnboundedReceiver<Out>) {
    let mut outbox = Outbox {
        bot: gateway.bot.clone(),
        gateway,
        scope,
        questions: HashMap::new(),
        bubble: None,
        wanted: None,
        next_edit: Instant::now(),
        progress_unknown: false,
    };
    let mut typing = false;
    let mut next_typing = Instant::now();
    // What came while an answer was being said.
    let mut early = VecDeque::new();
    loop {
        let next = async {
            match early.pop_front() {
                Some(out) => Some(out),
                None => queue.recv().await,
            }
        };
        tokio::select! {
            out = next => match out {
                Some(Out::Typing(on)) => {
                    typing = on;
                    next_typing = Instant::now();
                }
                Some(Out::Speak(answer)) => outbox.speak(answer, &mut queue, &mut early).await,
                Some(out) => outbox.send(out).await,
                None => return,
            },
            () = tokio::time::sleep_until(outbox.next_edit), if outbox.stale() => {
                outbox.show_progress().await;
            }
            () = tokio::time::sleep_until(next_typing), if typing => {
                next_typing = Instant::now() + TYPING_EVERY;
                let action = with(scope.place(), json!({"action": "typing"}));
                if let Err(Error::Wait(time)) = outbox.bot.call("sendChatAction", &action).await {
                    next_typing = Instant::now() + time;
                }
            }
        }
    }
}

impl Outbox {
    fn stale(&self) -> bool {
        !self.progress_unknown
            && self.wanted.is_some()
            && self.wanted.as_ref() != self.bubble.as_ref().map(|(_, text)| text)
    }

    async fn send(&mut self, out: Out) {
        match out {
            Out::Contact => {
                if self.mark(false) {
                    // A lost notice must not generate another copy of itself.
                    let notice = json!({
                        "text": "I could not confirm delivery of an earlier message. I did not send it again.",
                        "disable_notification": true,
                    });
                    let arguments = with(self.scope.place(), notice);
                    if let Err(error) = self.bot.deliver("sendMessage", &arguments).await {
                        self.bot.log(&format!("delivery notice: {error}"));
                    }
                }
            }
            Out::Say(markdown) | Out::Speak(markdown) => {
                for part in text::chunks(&markdown, text::LIMIT) {
                    self.post(&part, json!({})).await;
                }
            }
            Out::Note(note) => {
                for part in text::chunks(&note, text::LIMIT) {
                    self.note(part).await;
                }
            }
            Out::Progress(Some(progress)) => {
                if self.wanted.is_none() {
                    // Work that ends at once needs no progress message.
                    self.next_edit = self.next_edit.max(Instant::now() + EDIT_EVERY);
                }
                self.wanted = Some(progress);
            }
            Out::Progress(None) => {
                self.wanted = None;
                self.progress_unknown = false;
                if let Some((id, _)) = self.bubble.take() {
                    self.refused("deleteMessage", json!({"message_id": id}))
                        .await;
                }
            }
            Out::Ask(question) => self.ask(question).await,
            Out::Settle { token, outcome } => {
                if let Some((id, text)) = self.questions.remove(&token) {
                    self.edit(id, &format!("{text}\n\n**{outcome}**")).await;
                }
            }
            Out::Typing(_) => {}
        }
    }

    /// Before the first attempt, leave a marker that survives even a process
    /// crash. A later success must not erase an earlier missing receipt.
    fn mark(&self, on: bool) -> bool {
        self.gateway
            .state()
            .set_unconfirmed(self.scope, on)
            .unwrap_or_else(|error| {
                self.bot
                    .log(&format!("cannot record Telegram delivery: {error}"));
                false
            })
    }

    async fn tracked<T>(&self, send: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
        let armed = self.mark(true);
        let result = send.await;
        if result.as_ref().is_err_and(Error::unknown) {
            self.bot.log("Telegram delivery unknown. Not sending again");
        } else if armed {
            self.mark(false);
        }
        result
    }

    /// A failed recording can fall back to text. Once the upload starts,
    /// only a definite refusal permits that fallback.
    async fn speak(
        &mut self,
        answer: String,
        queue: &mut UnboundedReceiver<Out>,
        early: &mut VecDeque<Out>,
    ) {
        let (words, whole) = text::spoken(&answer);
        if !self.gateway.voice.speaks() || words.is_empty() || words.chars().count() > SPOKEN {
            return self.send(Out::Say(answer)).await;
        }
        if !whole {
            self.send(Out::Say(answer.clone())).await;
        }
        let gateway = self.gateway.clone();
        let recording = gateway.voice.say(&words);
        let mut recording = std::pin::pin!(recording);
        let clip = loop {
            tokio::select! {
                done = &mut recording => break match done {
                    Some(Ok(clip)) => Ok(clip),
                    Some(Err(cause)) => Err(cause.to_string()),
                    None => Err("There is no speech service".into()),
                },
                out = queue.recv() => match out {
                    Some(out) => early.push_back(out),
                    None => break Err("the gateway is stopping".into()),
                },
            }
        };
        let done = match clip {
            Ok(clip) => {
                let place = self.scope.place();
                let mut pause = Backoff::default();
                loop {
                    match self.tracked(gateway.bot.speak(&place, &clip.bytes)).await {
                        Err(error) if error.unknown() => return,
                        Err(error @ (Error::Wait(_) | Error::Network(_))) => {
                            tokio::time::sleep(pause.after(&error)).await
                        }
                        done => break done.map_err(|error| error.to_string()),
                    }
                }
            }
            Err(cause) => Err(cause),
        };
        if let Err(cause) = done {
            self.bot
                .log(&format!("an answer was not said aloud: {cause}"));
            if whole {
                self.send(Out::Say(answer)).await;
            }
            self.send(Out::Note(format!(
                "This answer could not be said aloud: {cause}."
            )))
            .await;
        }
    }

    /// Deliver and log a refusal.
    async fn refused(&self, method: &str, arguments: Value) -> Option<Value> {
        let arguments = with(self.scope.place(), arguments);
        let send = self.bot.deliver(method, &arguments);
        let result = if method == "sendMessage" {
            self.tracked(send).await
        } else {
            send.await
        };
        match result {
            Ok(result) => Some(result),
            Err(error) => {
                self.bot.log(&format!("{method}: {error}"));
                None
            }
        }
    }

    /// Only refusals with a retry time can be repeated.
    async fn note(&self, text: String) {
        let channel = Channel(self.bot.clone());
        let mut message = Outbound::text(self.scope.address(), text);
        message.silent = true;
        let mut pause = Backoff::default();
        loop {
            let armed = self.mark(true);
            let sent = channel.send("", &message).await;
            if armed && !matches!(sent, Sent::Unknown { .. }) {
                self.mark(false);
            }
            let wait = match sent {
                Sent::Delivered(_) => return,
                Sent::Refused {
                    reason,
                    retry_after_ms: None,
                } => {
                    self.bot.log(&format!("sendMessage: {reason}"));
                    return;
                }
                Sent::Refused {
                    retry_after_ms: Some(after),
                    ..
                } => Duration::from_millis(after).max(pause.longer()),
                Sent::Unknown { reason } => {
                    self.bot
                        .log(&format!("sendMessage: delivery unknown: {reason}"));
                    return;
                }
            };
            tokio::time::sleep(wait).await;
        }
    }

    /// Send one message in Markdown and return its number. Text that Telegram cannot
    /// format goes out as it is.
    async fn post(&self, part: &str, more: Value) -> Option<i64> {
        let more = with(more, json!({"link_preview_options": {"is_disabled": true}}));
        let html = text::html(part);
        if !html.is_empty() {
            let styled = with(more.clone(), json!({"text": html, "parse_mode": "HTML"}));
            let arguments = with(self.scope.place(), styled);
            match self
                .tracked(self.bot.deliver("sendMessage", &arguments))
                .await
            {
                Ok(sent) => return sent["message_id"].as_i64(),
                Err(Error::Refused(400, _)) => {}
                Err(error) => {
                    self.bot.log(&format!("sendMessage: {error}"));
                    return None;
                }
            }
        }
        let sent = self.refused("sendMessage", with(more, json!({"text": part})));
        sent.await?["message_id"].as_i64()
    }

    async fn edit(&self, id: i64, part: &str) {
        let styled = json!({"message_id": id, "text": text::html(part), "parse_mode": "HTML"});
        let arguments = with(self.scope.place(), styled);
        if let Err(Error::Refused(400, _)) = self.bot.deliver("editMessageText", &arguments).await {
            self.refused("editMessageText", json!({"message_id": id, "text": part}))
                .await;
        }
    }

    /// If creation was uncertain, there is no ID we can safely edit.
    async fn show_progress(&mut self) {
        self.next_edit = Instant::now() + EDIT_EVERY;
        let Some(wanted) = self.wanted.clone() else {
            return;
        };
        let shown = json!({"text": wanted, "link_preview_options": {"is_disabled": true}});
        let (method, more) = match &self.bubble {
            Some((id, _)) => ("editMessageText", json!({"message_id": id})),
            None => ("sendMessage", json!({"disable_notification": true})),
        };
        let arguments = with(self.scope.place(), with(shown, more));
        let send = self.bot.call(method, &arguments);
        let result = if self.bubble.is_none() {
            self.tracked(send).await
        } else {
            send.await
        };
        match result {
            Ok(sent) => {
                let sent = sent["message_id"].as_i64();
                let id = self.bubble.as_ref().map(|(id, _)| *id).or(sent);
                self.bubble = id.map(|id| (id, wanted));
            }
            Err(Error::Wait(time)) => self.next_edit = Instant::now() + time,
            Err(error) if self.bubble.is_none() && error.unknown() => self.progress_unknown = true,
            Err(Error::Network(_)) => self.next_edit = Instant::now() + 4 * EDIT_EVERY,
            Err(Error::Refused(..)) => {
                // Unchanged, or someone deleted it. Do not insist on this text.
                match &mut self.bubble {
                    Some((_, text)) => *text = wanted,
                    None => self.wanted = None,
                }
            }
        }
    }

    async fn ask(&mut self, question: Question) {
        let Question {
            token,
            mut text,
            file,
            allow,
            deny,
        } = question;
        // Nobody can allow what they cannot read in full.
        let mut readable = true;
        if let Some(file) = file {
            let mut pause = super::api::Backoff::default();
            let place = self.scope.place();
            loop {
                match self
                    .tracked(self.bot.upload(&place, "action.json", &file))
                    .await
                {
                    Ok(()) => break,
                    Err(error @ Error::Wait(_)) => tokio::time::sleep(pause.after(&error)).await,
                    Err(error) => {
                        self.bot.log(&format!("sendDocument: {error}"));
                        readable = false;
                        text += "\n\nThe whole action could not be sent, so it can only be refused here.";
                        break;
                    }
                }
            }
        }
        let mut buttons = vec![json!({"text": deny, "callback_data": format!("d:{token}")})];
        if readable {
            let allow = json!({"text": allow, "callback_data": format!("a:{token}")});
            buttons.insert(0, allow);
        }
        let mut parts = text::chunks(&text, QUESTION);
        let Some(last) = parts.pop() else { return };
        for part in parts {
            self.post(&part, json!({})).await;
        }
        let keyboard = json!({"reply_markup": {"inline_keyboard": [buttons]}});
        if let Some(id) = self.post(&last, keyboard).await {
            self.questions.insert(token, (id, last));
        }
    }
}
