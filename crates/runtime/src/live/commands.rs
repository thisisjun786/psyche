// SPDX-License-Identifier: AGPL-3.0-only
use super::{driver::Driver, *};
use psys_loop::{Event as Input, Run, State, Why};
use psys_session_journal::Session;
use psys_types::{Entry, Message, Speaker};
fn respond<T>(reply: Reply<T>, result: Result<T, Error>) -> Result<(), Error> {
    let fatal = match &result {
        Err(error @ (Error::Store(_) | Error::Unavailable(_))) => Err(error.clone()),
        _ => Ok(()),
    };
    let _ = reply.send(result);
    fatal
}

/// A rebuild has a frozen conversation. Only a withdrawal can amend it
/// while the model is working. Keep other commands and their permits in
/// order for the driver, without looking past a stop or a close.
#[derive(Default)]
pub(super) struct Inbox {
    pub(super) incoming: Option<mpsc::UnboundedReceiver<Queued>>,
    held: std::collections::VecDeque<Queued>,
}

impl Inbox {
    pub(super) async fn next(&mut self) -> Command {
        if let Some((command, _)) = self.held.pop_front() {
            return command;
        }
        self.incoming
            .as_mut()
            .expect("running driver")
            .recv()
            .await
            .map_or(Command::Close, |(cmd, _)| cmd)
    }

    pub(super) async fn withdrawal(&mut self) -> Option<(psys_types::SourceRef, Reply<()>)> {
        let Some(rx) = &mut self.incoming else {
            return std::future::pending().await;
        };
        while let Some(queued) = rx.recv().await {
            match queued {
                (Command::Forget(source, reply), _) => return Some((source, reply)),
                (Command::Close | Command::Stop(..), _) => {
                    self.held.push_back(queued);
                    break;
                }
                _ => self.held.push_back(queued),
            }
        }
        None
    }
}

impl Driver {
    pub(super) async fn withdraw(
        &mut self,
        source: psys_types::SourceRef,
        reply: Reply<()>,
    ) -> Result<(), Error> {
        let gone = self.forget(source).await;
        if gone.is_ok() {
            self.discard_early();
        }
        respond(reply, gone)
    }

    pub(super) async fn say(
        &mut self,
        text: String,
        files: Vec<Attachment>,
        delivery: Delivery,
        speaker: Option<Speaker>,
    ) -> Result<MessageId, Error> {
        self.check_files(&files)?;
        if !self.children.unconfirmed.is_empty() {
            self.children.unconfirmed.clear();
            self.active = true;
            self.effects().await?;
        }
        // The reducer can be done while a worker probe still holds the
        // previous answer. Starting another run would discard that answer.
        if self.run.state == State::Stopping
            || (self.active && self.run.state == State::Ended)
            || !self.children.unconfirmed.is_empty()
        {
            return Err(Error::Busy);
        }
        if self.run.why == Why::StillRunning && !self.cut().await? {
            return Err(Error::Busy);
        }
        if self.unsure {
            let gone = match &mut self.workers {
                Some(workers) => workers.objection().await.is_none(),
                None => true,
            };
            if gone {
                self.tell_confirmed().await?;
            }
            // From here on a stop is about the new run.
            self.unsure = false;
        }
        if self.run.state == State::Ended {
            let next = RunId(
                self.session
                    .run()
                    .0
                    .checked_add(1)
                    .ok_or(Error::Invalid("run id exhausted"))?,
            );
            let session = Session::open(
                self.session.key().clone(),
                next,
                &self.app.parts.gate,
                self.journal.clone(),
            )
            .await?
            .with_arrival(self.app.arrival());
            self.session = self.app.parts.plugs.on_clock(session);
            self.run = Run::new(self.run.limits);
            self.active = false;
            self.answer = None;
            self.refused.clear();
            self.allowed.clear();
            self.wake = None;
        }
        if !self.active {
            self.recheck_tasks();
            // Attach dependencies before accepting words. A resume may change
            // future runs, but cannot drop an unfinished run's requirements.
            for part in self.app.health.engines() {
                let Some(marker) = part.marker() else {
                    continue;
                };
                self.session.note(&marker).await?;
            }
        }
        let id = MessageId(self.session.read().len() as u64 + 1);
        let (files, hold) = match self.session.files() {
            Some(store) if !files.is_empty() => {
                // The journal is untouched, so a full disk ends only this message.
                let (files, hold) = store
                    .put(files)
                    .await
                    .map_err(|_| Error::Files("Could not save the attached files.".into()))?;
                (files, Some(hold))
            }
            _ => (vec![], None),
        };
        let words = Entry::Words(Message {
            id,
            text,
            delivery,
            files,
            speaker,
        });
        if self.active {
            self.transition(Input::Said { id, delivery }, vec![words])
                .await?;
        } else {
            // A new run must never leave a lone arrival awaiting Go.
            let before = self.run.clone();
            self.run.on(Input::Said { id, delivery });
            replay::reserve_opening(&mut self.run);
            if let Err(error) = self.transition(Input::Go, vec![words]).await {
                self.run = before;
                return Err(error);
            }
            self.active = true;
        }
        if let Some(hold) = hold {
            hold.commit();
        }
        // The caller can ask about it before the next events are told.
        self.feed.follow(self.session.items()?);
        Ok(id)
    }
    pub(super) async fn command(&mut self, cmd: Command) -> Result<(), Error> {
        match cmd {
            // Do not queue revival effects behind a repair probe. A stop
            // during that wait must reconcile only work that already exists.
            Command::Resume(reply) if self.deferred.is_some() && self.needs_repair() => {
                respond(reply, Err(Error::Busy))?;
            }
            Command::Resume(reply) => {
                // Like opening, a failed recovery must close this writer. It
                // may already have settled some of the recorded launches.
                let result = self.resume_deferred().await;
                let _ = reply.send(result.clone());
                result?;
            }
            Command::Say(_, _, _, _, r) if self.deferred.is_some() => respond(r, Err(Error::Busy))?,
            Command::Answer(_, _, r) if self.deferred.is_some() => respond(r, Err(Error::Busy))?,
            Command::Worker(part, success, reply) => {
                respond(reply, self.worker_progress(part, success).await)?;
            }
            Command::Say(text, files, delivery, speaker, r) => {
                respond(r, self.say(text, files, delivery, speaker).await)?;
            }
            Command::Answer(id, d, r) => {
                respond(r, self.decide(id, d).await)?;
            }
            Command::Stop(next, r) => {
                self.stop = next;
                self.end_early().await?;
                let confirmed = self.run.why == Why::StillRunning && self.cut().await?;
                // A terminal reducer ignores Stop. Honor it here if repair
                // still holds the unpublished answer.
                if self.active && self.run.state == State::Ended && self.run.why == Why::Answer {
                    self.run.why = Why::Stopped;
                    self.answer = None;
                }
                if !self.children.unconfirmed.is_empty() {
                    self.children.unconfirmed.clear();
                    self.active = true;
                }
                if self.active {
                    self.input(Input::Stop).await?;
                    if self.deferred.is_some() {
                        self.stop_recovered().await?;
                    }
                    self.effects().await?;
                    self.deferred = None;
                }
                self.stop_tasks().await?;
                if let Some(workers) = &mut self.workers
                    && let Some(reason) = workers.objection().await
                {
                    let _ = r.send(Err(Error::Failure(reason)));
                    return Ok(());
                }
                let mut survivors = self.children.unconfirmed.clone();
                let uncertain = !confirmed && self.run.why == Why::StillRunning;
                if uncertain {
                    survivors.extend(
                        self.run
                            .survivors
                            .iter()
                            .copied()
                            .filter(|a| a.kind != Kind::Child),
                    );
                }
                let _ = r.send(Ok(if uncertain || !survivors.is_empty() {
                    Stopped::StillRunning(survivors)
                } else {
                    self.tell_confirmed().await?;
                    Stopped::Stopped
                }));
            }
            Command::StopChild(session, r) => {
                let taken = self.children.stop_one(&session);
                respond(r, Ok(if taken { Status::Taken } else { Status::Late }))?;
            }
            Command::Close => {
                self.end_early().await?;
                let gone = self.stop_tasks().await? && self.tasks_gone().await;
                if !self.cut().await? || !gone {
                    return Err(Error::Failure("worker termination unconfirmed".into()));
                }
                // Inspection alone must not turn a crash into a clean park.
                if self.active && self.deferred.is_none() {
                    self.session.note("parked").await?;
                }
                self.closing = true;
            }
            Command::Forget(source, r) => self.withdraw(source, r).await?,
            Command::TakeBack(id, r) => {
                respond(r, self.take_back(id).await)?;
            }
            Command::Note(plug, note, r) => {
                respond(r, self.edit(Entry::Note(plug, note)).await)?;
            }
            Command::Shorten(words, r) => {
                respond(r, self.shorten(words).await)?;
            }
            Command::Compact(focus, r) => {
                let taken = if self.active {
                    Err(Error::Busy)
                } else {
                    self.compact = Some(focus);
                    Ok(())
                };
                respond(r, taken)?;
            }
            Command::Model(format, model, effort, thinking, r) => {
                let change = Entry::ModelChanged {
                    format,
                    model,
                    effort,
                    thinking,
                    reason: "caller changed model settings".into(),
                };
                let changed = self.edit(change).await;
                if changed.is_ok() {
                    self.discard_early();
                }
                respond(r, changed)?;
            }
        }
        Ok(())
    }
    fn streak(&self, part: &Module) -> Result<(String, u32), Error> {
        let prefix = part
            .failures()
            .ok_or(Error::Invalid("not a background worker"))?;
        // A worker can span several turns. Its streak ends at confirmed
        // progress, never at a new prompt, a wake or a process restart.
        let prior = self
            .session
            .read()
            .iter()
            .rev()
            .find_map(|line| {
                if !line.0.contains(&prefix) {
                    return None;
                }
                let raw = serde_json::from_str::<serde_json::Value>(&line.0).ok()?;
                raw["note"]
                    .as_str()?
                    .strip_prefix(&prefix)?
                    .parse::<u32>()
                    .ok()
            })
            .unwrap_or_default();
        Ok((prefix, prior))
    }

    pub(super) fn worker_counts(&self) -> impl Iterator<Item = (Module, u32)> + '_ {
        self.app.health.workers().map(|part| {
            let count = if self
                .held
                .as_ref()
                .is_some_and(|workers| workers.contains(part))
            {
                Live::WORKER_FAILURE_LIMIT
            } else {
                self.streak(part).expect("known worker").1
            };
            (part.clone(), count)
        })
    }

    pub(super) fn needs_repair(&self) -> bool {
        self.worker_counts()
            .any(|(_, count)| count >= Live::WORKER_FAILURE_LIMIT)
    }

    pub(super) async fn worker_progress(
        &mut self,
        part: Module,
        success: bool,
    ) -> Result<u32, Error> {
        let (prefix, prior) = self.streak(&part)?;
        let count = if success { 0 } else { prior.saturating_add(1) };
        if prior != count {
            let marker = format!("{prefix}{count}");
            self.session.note(&marker).await?;
        }
        if success && let Some(workers) = &mut self.held {
            workers.retain(|worker| *worker != part);
        }
        Ok(count)
    }

    async fn edit(&mut self, event: Entry) -> Result<(), Error> {
        if self.active {
            return Err(Error::Busy);
        }
        self.session.record(event).await?;
        self.feed.follow(self.session.items()?);
        self.recheck_tasks();
        Ok(())
    }
}
