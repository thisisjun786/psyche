// SPDX-License-Identifier: AGPL-3.0-only
//! The app that asks. It stays responsible until the other core accepts.
use super::{Decline, Link, Message, Refusal, Reply, Report, Request, Result, Status};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Ours,
    Theirs,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    /// Safe to send. The other app does not have it.
    Ready,
    Sent,
    /// Nobody knows whether the send arrived. Inquire before sending again.
    Unsure,
    Waiting,
    Running,
    /// The other app is finding out what happened before its restart.
    Checking,
    /// A stop was asked for. The work may still go on.
    Stopping,
    /// The other app confirmed that the work and its children have ended.
    Stopped,
    Declined(Decline),
    Answered,
}

impl State {
    fn ended(&self) -> bool {
        matches!(self, Self::Stopped | Self::Declined(_) | Self::Answered)
    }
}

/// The most the other app has said about a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Known {
    Nothing,
    Received,
    Accepted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Sending {
    app: String,
    request: Request,
    /// The person's own words. They stay here and are not sent.
    question: String,
    holder: String,
    state: State,
    /// How often it was sent. A late reply about an earlier send proves nothing.
    attempts: u32,
    known: Known,
    /// Held until its holder takes it.
    answer: Option<(Box<Report>, bool)>,
}

/// An answer beside what was asked and what was handed over, which may differ.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub question: String,
    pub goal: String,
    pub report: Report,
    /// A stop had been asked for. The core decides what the result still counts
    /// for, but the work was done and must not be shown as stopped.
    pub after_stop: bool,
}

/// Every request this app sent.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(from = "Saved")]
pub struct Outbox {
    sent: BTreeMap<String, Sending>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    sent: BTreeMap<String, Sending>,
}

impl From<Saved> for Outbox {
    fn from(Saved { mut sent }: Saved) -> Self {
        for sending in sent.values_mut() {
            if sending.state == State::Sent {
                sending.state = State::Unsure;
            }
        }
        Self { sent }
    }
}

impl Outbox {
    /// Note the work before sending it. `question` is what the person asked and
    /// `holder` is who waits for the answer.
    pub fn add(
        &mut self,
        link: &Link,
        request: Request,
        question: &str,
        holder: &str,
    ) -> Result<()> {
        request.check()?;
        if self.sent.contains_key(&request.id) {
            return Err(Refusal::ReusedId);
        }
        if !link.peer.abilities.contains(&request.ability) {
            return Err(Refusal::Ability);
        }
        let sending = Sending {
            app: link.peer().into(),
            question: question.into(),
            holder: holder.into(),
            state: State::Ready,
            attempts: 0,
            known: Known::Nothing,
            answer: None,
            request,
        };
        self.sent.insert(sending.request.id.clone(), sending);
        Ok(())
    }

    fn with(&mut self, link: &Link, id: &str) -> Result<&mut Sending> {
        self.sent
            .get_mut(id)
            .filter(|sending| sending.app == link.peer())
            .ok_or(Refusal::NoSuchWork)
    }

    /// Save the outbox before the frame leaves. An uncertain send is refused
    /// until the other app has said that it does not have the request.
    pub fn send(&mut self, link: &Link, id: &str) -> Result<Message> {
        let sending = self.with(link, id)?;
        match sending.state {
            State::Ready => {}
            State::Sent | State::Unsure => return Err(Refusal::Unsure),
            _ => return Err(Refusal::State),
        }
        sending.state = State::Sent;
        sending.attempts += 1;
        Ok(Message::Offer(Box::new(sending.request.clone())))
    }

    /// The connection ended. A send without a reply becomes uncertain.
    pub fn lost(&mut self, app: &str) {
        for sending in self.sent.values_mut().filter(|s| s.app == app) {
            if sending.state == State::Sent {
                sending.state = State::Unsure;
            }
        }
    }

    pub fn inquire(&mut self, link: &Link, id: &str) -> Result<Message> {
        let sending = self.with(link, id)?;
        if sending.attempts == 0 || sending.state.ended() {
            return Err(Refusal::State);
        }
        Ok(Message::Inquire {
            id: id.into(),
            attempt: sending.attempts,
        })
    }

    /// Ask for a stop, again if need be. None means that nothing is left to stop.
    pub fn stop(&mut self, link: &Link, id: &str) -> Result<Option<Message>> {
        let sending = self.with(link, id)?;
        if sending.state.ended() {
            return Ok(None);
        }
        if sending.attempts == 0 {
            sending.state = State::Stopped;
            return Ok(None);
        }
        sending.state = State::Stopping;
        Ok(Some(Message::Stop { id: id.into() }))
    }

    /// Take in a reply. Replies may repeat or arrive late, and work never moves
    /// backwards. An error leaves the state as it was.
    pub fn hear(&mut self, link: &Link, reply: Reply) -> Result<()> {
        let sending = self.with(link, &reply.id)?;
        if sending.attempts == 0 {
            return Err(Refusal::State);
        }
        if sending.state.ended() {
            return Ok(());
        }
        let stopping = sending.state == State::Stopping;
        let (known, state) = match reply.status {
            Status::Unknown { .. } | Status::NeverReceived if sending.known > Known::Nothing => {
                return Err(Refusal::Forgotten);
            }
            Status::Unknown { attempt } => {
                if sending.state == State::Unsure && attempt == sending.attempts {
                    sending.state = State::Ready;
                }
                return Ok(());
            }
            Status::NeverReceived => (Known::Nothing, State::Stopped),
            Status::Waiting if sending.known == Known::Accepted => return Ok(()),
            Status::Waiting => (Known::Received, State::Waiting),
            Status::Declined(_) if sending.known == Known::Accepted => return Err(Refusal::State),
            Status::Declined(why) => (Known::Received, State::Declined(why)),
            // A reply from before the restart can arrive after `Checking`.
            Status::Running if sending.state == State::Checking => return Ok(()),
            Status::Running => (Known::Accepted, State::Running),
            Status::Checking => (Known::Accepted, State::Checking),
            Status::Stopping => (Known::Accepted, State::Stopping),
            Status::Stopped => (sending.known.max(Known::Received), State::Stopped),
            Status::Finished(report) => {
                report.check()?;
                sending.answer = Some((report, stopping));
                (Known::Accepted, State::Answered)
            }
        };
        sending.known = known;
        // Only an end replaces a stop that is under way.
        if !stopping || state.ended() {
            sending.state = state;
        }
        Ok(())
    }

    pub fn state(&self, id: &str) -> Option<&State> {
        self.sent.get(id).map(|sending| &sending.state)
    }

    /// Who answers for the work now. It returns to this app when the work ends.
    pub fn responsible(&self, id: &str) -> Option<Side> {
        self.sent.get(id).map(|sending| {
            if sending.known == Known::Accepted && !sending.state.ended() {
                Side::Theirs
            } else {
                Side::Ours
            }
        })
    }

    /// Someone else in this app now waits for the answer.
    pub fn hand_to(&mut self, id: &str, holder: &str) -> Result<()> {
        let sending = self.sent.get_mut(id).ok_or(Refusal::NoSuchWork)?;
        sending.holder = holder.into();
        Ok(())
    }

    /// The answer, once, and only for whoever holds the question now. Save the
    /// outbox before showing it.
    pub fn answer(&mut self, id: &str, holder: &str) -> Result<Option<Answer>> {
        let sending = self.sent.get_mut(id).ok_or(Refusal::NoSuchWork)?;
        if sending.holder != holder {
            return Err(Refusal::Holder);
        }
        Ok(sending.answer.take().map(|(report, after_stop)| Answer {
            question: sending.question.clone(),
            goal: sending.request.goal().into(),
            report: *report,
            after_stop,
        }))
    }
}
