// SPDX-License-Identifier: MIT
use super::*;
use psyche_loop::Found;
use psyche_outlets::outlets::Narrow;
use psyche_permission::{Answer, Decision as Judgment};
use psyche_record::tools::{Effect, LaunchError};

impl Driver {
    pub(in crate::live) async fn decide(
        &mut self,
        q: QuestionId,
        decision: Decision,
    ) -> Result<Status, Error> {
        let items = self.session.items()?;
        let Some((call, why)) = items.iter().find_map(|i| match &i.event {
            Entry::Question { id, call, why, .. } if *id == q && i.run == self.session.run() => {
                Some((call, why))
            }
            _ => None,
        }) else {
            return Ok(Status::Late);
        };
        let Act { id, rev, .. } = call.act;
        if self.run.acts.get(id as usize) != Some(&(call.act, Mark::Waiting))
            || items
                .iter()
                .any(|i| matches!(i.event, Entry::QuestionClosed { id, .. } if id == q))
        {
            return Ok(Status::Late);
        }
        let (yes, event) = match decision {
            Decision::Yes => (true, Input::Yes { id, rev }),
            Decision::No => (false, Input::No { id, rev }),
        };
        let mut entries = vec![Entry::QuestionClosed { id: q, yes }];
        if !yes {
            let (how, text) = match why {
                QuestionWhy::Unknown => (Outcome::Unknown, "The earlier outcome is unknown."),
                QuestionWhy::Permission => (Outcome::Blocked, "Permission denied."),
            };
            entries.extend(self.ordered_slots(vec![], Some((call.act, how, text)))?);
        }
        self.transition(event, entries).await?;
        Ok(Status::Taken)
    }
    pub(in crate::live) async fn action(&mut self, effect: Do) -> Result<(), Error> {
        match effect {
            Do::Judge(a) => {
                self.settled().await?;
                let (_, call) = self.call(a)?;
                let refusal = if call.args == psyche_record::MASKED_ARGUMENTS {
                    Some(HIDDEN_CALL.to_owned())
                } else if a.kind == Kind::Outward
                    && let Some(workers) = &mut self.workers
                {
                    workers.objection().await
                } else {
                    None
                };
                if let Some(reason) = refusal {
                    let entries =
                        self.ordered_slots(vec![], Some((a, Outcome::Blocked, &reason)))?;
                    return self
                        .transition(
                            Input::Denied {
                                id: a.id,
                                rev: a.rev,
                            },
                            entries,
                        )
                        .await;
                }
                let approved = self.run.acts[a.id as usize].1 == Mark::Answered;
                let answer =
                    approved.then(|| Answer::new(self.session.key(), self.session.run(), &call));
                let objection = self.outlets().before(&call).await?;
                let items = self.session.items()?;
                let opening = delegation::settings(&items)?;
                let child = self.child_grant(&call, opening);
                let available = opening.tools.iter().any(|t| t.name == call.tool)
                    && opening.grant.tools.contains(&call.tool)
                    && if a.kind == Kind::Child {
                        child.is_some()
                    } else {
                        self.workers.is_some()
                    };
                let old_outward = a.kind == Kind::Outward
                    && self
                        .session
                        .proposed(self.session.run(), a.id)
                        .is_none_or(|seq| seq <= self.opened);
                let risk = a.kind == Kind::Outward
                    && !self.run.accepted_risk(a)
                    && risk::uncertain(&items, &call);
                let decision = if !available || matches!(objection, Narrow::Deny(_)) {
                    Judgment::Denied
                } else {
                    self.app.parts.gate.decide(
                        self.session.key(),
                        self.session.run(),
                        call,
                        answer.as_ref(),
                    )
                };
                let (id, rev) = (a.id, a.rev);
                let event = match decision {
                    Judgment::Denied => {
                        let text = if available {
                            "Blocked by policy."
                        } else {
                            "Not available now."
                        };
                        let entries =
                            self.ordered_slots(vec![], Some((a, Outcome::Blocked, text)))?;
                        return self.transition(Input::Denied { id, rev }, entries).await;
                    }
                    _ if risk => Input::Unsure { id, rev },
                    Judgment::Ask => Input::Ask { id, rev },
                    Judgment::Allowed(_)
                        if !approved && (old_outward || matches!(objection, Narrow::Ask(_))) =>
                    {
                        Input::Ask { id, rev }
                    }
                    Judgment::Allowed(grant) => {
                        if let Some(child) = child {
                            return self.authorize_child(grant, child).await;
                        }
                        self.allowed.insert(id, grant);
                        Input::Allowed { id, rev }
                    }
                };
                self.input(event).await?;
            }
            Do::AskPerson(a) => {
                let (call_id, call) = self.call(a)?;
                let items = self.session.items()?;
                let open = items.iter().any(|i| {
                    let Entry::Question { call: old, id, .. } = &i.event else {
                        return false;
                    };
                    i.run == self.session.run()
                        && old == &call
                        && !items.iter().any(|x| {
                            x.run == i.run
                                && matches!(&x.event,Entry::QuestionClosed{id:q,..} if id==q)
                        })
                });
                if !open {
                    let id = QuestionId(self.session.read().len() as u64 + 1);
                    self.session
                        .record(Entry::Question {
                            id,
                            call_id,
                            call,
                            why: if items
                                .iter()
                                .rev()
                                .filter(|i| i.run == self.session.run())
                                .find_map(|i| match i.event {
                                    Entry::Loop(Input::Checked { id, found }) if id == a.id => {
                                        Some(found == Found::CannotTell)
                                    }
                                    Entry::Loop(Input::Ask { id, .. }) if id == a.id => Some(false),
                                    _ => None,
                                })
                                .unwrap_or(false)
                            {
                                QuestionWhy::Unknown
                            } else {
                                QuestionWhy::Permission
                            },
                        })
                        .await?;
                }
                if self.app.child {
                    self.refuse_question(a).await?;
                }
                self.settled().await?;
            }
            Do::Spawn(a) if self.call(a)?.1.tool == delegation::NAME => {
                if let Some(mut job) = self.child_job(a)? {
                    // Reconcile an old launch before accepting another prompt.
                    // A live child signals readiness and keeps running in parallel.
                    let (ready, opened) = oneshot::channel();
                    let reopening = job.reopening;
                    job.ready = reopening.then_some(ready);
                    self.children.launch(self.app.clone(), job);
                    if reopening && opened.await == Ok(true) {
                        while self.children.running.contains(&a.id) {
                            let done = self.children.next().await?;
                            self.collect_child(done, false).await?;
                        }
                    }
                } else {
                    self.input(Input::ChildDone { id: a.id }).await?;
                }
            }
            Do::Spawn(a) => {
                // On revival the reducer reissues Spawn for every handed
                // child. An existing start stays pending until the parent
                // collects it or ends. Never launch that child a second time.
                let (id, _) = self.call(a)?;
                let run = self.session.run();
                let proposal = self
                    .session
                    .proposed(run, a.id)
                    .ok_or(Error::Invalid("missing child proposal"))?;
                let items = self.session.items()?;
                let latest = items
                    .iter()
                    .rev()
                    .filter(|i| i.run == run && i.seq > proposal)
                    .find_map(|i| match &i.event {
                        Entry::ChildStarted(c) if c.call_id == id => Some(false),
                        Entry::ChildSettled(c) if c.call_id == id => Some(true),
                        _ => None,
                    });
                match latest {
                    Some(true) => self.input(Input::ChildDone { id: a.id }).await?,
                    Some(false) => {}
                    None => return Err(Error::Invalid("missing child start")),
                }
            }
            Do::Run(a) => {
                let grant = self
                    .allowed
                    .remove(&a.id)
                    .ok_or(Error::Invalid("missing authorization"))?;
                let begun = self
                    .session
                    .begin(vec![grant])
                    .await
                    .map_err(|_| Error::Invalid("authorization rejected"))?
                    .pop()
                    .ok_or(Error::Invalid("missing begin"))?;
                let w = self
                    .workers
                    .as_mut()
                    .ok_or(Error::Invalid("tools unavailable"))?;
                match w.launch(&mut self.session, begun).await {
                    Ok(()) => {}
                    Err(LaunchError::Spawn(reason)) => {
                        w.enqueue_failure(a, ActResult::Failed(reason))
                    }
                    Err(LaunchError::Unknown(_)) => w.enqueue_failure(a, ActResult::Unknown),
                    Err(LaunchError::Refused(_)) => return Err(Error::Invalid("launch refused")),
                }
            }
            Do::CheckEarlier(a) => {
                // The current act has no receipt. An earlier Unknown remains
                // uncertain until the person explicitly accepts this risk.
                self.input(Input::Checked {
                    id: a.id,
                    found: Found::CannotTell,
                })
                .await?;
            }
            Do::Check(a) => {
                self.settled().await?;
                // A normal worker reply can be durable with Gone even if
                // the process died before Checked. Never replace that reply.
                if self.run.interrupting() && self.has_worker_reply(a)? {
                    return self
                        .input(Input::Checked {
                            id: a.id,
                            found: Found::Happened,
                        })
                        .await;
                }
                let outcome = self
                    .workers
                    .as_ref()
                    .ok_or(Error::Invalid("missing recovery adapter"))?
                    .check(&mut self.session, a)
                    .await?;
                if self.run.interrupting() {
                    let text = workers::cut_output(&self.session, a.id).unwrap_or_default();
                    let (found, how) = match outcome {
                        Effect::Happened => (Found::Happened, Outcome::Done),
                        Effect::DidNotHappen => (Found::Not, Outcome::Blocked),
                        Effect::Unknown => (Found::CannotTell, Outcome::Unknown),
                    };
                    let entry = Entry::ToolResult {
                        id: self.call(a)?.0,
                        how,
                        text,
                        view: 0..usize::MAX,
                    };
                    return self
                        .transition(Input::Checked { id: a.id, found }, vec![entry])
                        .await;
                }
                let (found, entries) = match outcome {
                    Effect::Happened => (
                        Found::Happened,
                        vec![
                            ActResult::Completed("Completed before restart.".into())
                                .into_entry(self.call(a)?.0),
                        ],
                    ),
                    Effect::DidNotHappen => (Found::Not, vec![]),
                    Effect::Unknown => (
                        Found::CannotTell,
                        vec![Entry::ToolResult {
                            id: self.call(a)?.0,
                            how: Outcome::Unknown,
                            text: "The outcome is unknown. Do not repeat this action.".into(),
                            view: 0..usize::MAX,
                        }],
                    ),
                };
                self.transition(Input::Checked { id: a.id, found }, entries)
                    .await?;
            }
            _ => return Err(Error::Invalid("unsupported action")),
        }
        Ok(())
    }

    fn has_worker_reply(&self, act: Act) -> Result<bool, Error> {
        let run = self.session.run();
        let proposal = self
            .session
            .proposed(run, act.id)
            .ok_or(Error::Invalid("missing proposal"))?;
        let (call_id, _) = self.call(act)?;
        Ok(self
            .session
            .items()?
            .iter()
            .rev()
            .take_while(|item| item.seq > proposal)
            .filter(|item| item.run == run)
            .any(|item| match &item.event {
                Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. } => {
                    *id == call_id && matches!(how, Outcome::Done | Outcome::Failed)
                }
                _ => false,
            }))
    }
}
