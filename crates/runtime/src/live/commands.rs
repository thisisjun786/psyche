// SPDX-License-Identifier: MIT
use super::{driver::Driver, *};
use psyche_loop::{Event as Input, Run, State, Why};
use psyche_record::Session;
use psyche_types::{Entry, Message};
impl Driver {
    pub(super) async fn say(
        &mut self,
        text: String,
        delivery: Delivery,
    ) -> Result<MessageId, Error> {
        if !self.children.unconfirmed.is_empty() {
            self.children.unconfirmed.clear();
            self.active = true;
            self.effects().await?;
        }
        if self.run.state == State::Stopping || !self.children.unconfirmed.is_empty() {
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
            self.session = Session::open(
                self.session.key().clone(),
                next,
                &self.app.parts.gate,
                self.journal.clone(),
            )
            .await?
            .with_hidden(self.app.parts.hidden.clone());
            self.run = Run::new(self.run.limits);
            self.active = false;
            self.answer = None;
            self.allowed.clear();
            self.wake = None;
        }
        let id = MessageId(self.session.read().len() as u64 + 1);
        let words = Entry::Words(Message { id, text, delivery });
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
        Ok(id)
    }
    pub(super) async fn command(&mut self, cmd: Command) -> Result<(), Error> {
        if let Command::StopLive(next, _) = &cmd {
            self.stop = next.clone();
        }
        match cmd {
            Command::Say(text, delivery, r) => {
                let _ = r.send(self.say(text, delivery).await);
            }
            Command::Answer(id, d, r) => {
                let _ = r.send(self.decide(id, d).await);
            }
            Command::Stop(r) | Command::StopLive(_, r) => {
                let confirmed = self.run.why == Why::StillRunning && self.cut().await?;
                if !self.children.unconfirmed.is_empty() {
                    self.children.unconfirmed.clear();
                    self.active = true;
                }
                if self.active {
                    self.input(Input::Stop).await?;
                    self.effects().await?;
                }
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
            Command::Close => {
                if !self.cut().await? {
                    return Err(Error::Failure("worker termination unconfirmed".into()));
                }
                if self.active {
                    self.session.note("parked").await?;
                }
                self.closing = true;
            }
            Command::Forget(source, r) => {
                let result = self.forget(source).await;
                let failed = match &result {
                    Err(Error::Store(e)) => Some(e.clone()),
                    _ => None,
                };
                let _ = r.send(result);
                if let Some(e) = failed {
                    return Err(e.into());
                }
            }
            Command::TakeBack(id, r) => {
                let _ = r.send(self.take_back(id).await);
            }
            Command::Note(plug, note, r) => {
                let _ = r.send(self.edit(Entry::Note(plug, note)).await);
            }
            Command::Shorten(words, r) => {
                let _ = r.send(self.shorten(words).await);
            }
            Command::Model(format, model, effort, thinking, r) => {
                let _ = r.send(
                    self.edit(Entry::ModelChanged {
                        format,
                        model,
                        effort,
                        thinking,
                        reason: "caller changed model settings".into(),
                    })
                    .await,
                );
            }
        }
        Ok(())
    }
    async fn edit(&mut self, event: Entry) -> Result<(), Error> {
        if self.active {
            return Err(Error::Busy);
        }
        self.session.record(event).await?;
        Ok(())
    }
}
