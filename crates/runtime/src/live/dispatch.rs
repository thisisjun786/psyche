// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::children::script::{self, CODE_TOOL};
use psys_loop::Found;
use psys_outlets::outlets::Narrow;
use psys_permission::{Answer, Decision as Judgment};
use psys_session_journal::tools::{Effect, LaunchError};

// Restore the call the person actually saw. A Yes in the reducer can
// also be the answer to an uncertainty question, which grants nothing.
fn confirmed(items: &[Item], run: RunId, call: &Call, after: u64) -> bool {
    let mut question = None;
    for item in items.iter().filter(|item| item.run == run) {
        match &item.event {
            Entry::Question {
                id,
                call: draft,
                why: QuestionWhy::Permission,
                ..
            } if draft == call => question = Some(*id),
            Entry::QuestionClosed { id, yes } if Some(*id) == question => {
                return *yes && item.seq > after;
            }
            _ => {}
        }
    }
    false
}

// An act number indexes one immutable call in this run. A positive answer
// may be durable before Allowed. Once Allowed is written, only Checked(Not)
// can return that outward act to judgment, advancing its revision by one.
fn renewable(items: &[Item], run: RunId, call: &Call, opened: u64) -> bool {
    let act = call.act;
    let mut allowed = None;
    let mut approved = false;
    for item in items.iter().filter(|i| i.run == run) {
        match &item.event {
            Entry::Question {
                call: prior, why, ..
            } if prior.act.id == act.id => {
                if *why != QuestionWhy::Permission
                    || prior.act.kind != act.kind
                    || prior.tool != call.tool
                    || prior.args != call.args
                {
                    return false;
                }
                approved = false;
            }
            Entry::Loop(Input::Yes { id, rev }) if *id == act.id => {
                approved = item.seq <= opened && *rev == act.rev && confirmed(items, run, call, 0);
            }
            Entry::Loop(Input::Allowed { id, rev }) if *id == act.id => {
                allowed = (item.seq <= opened).then_some(*rev);
                approved = false;
            }
            Entry::Loop(Input::Checked { id, found }) if *id == act.id => {
                approved = *found == Found::Not
                    && allowed.take().and_then(|rev| rev.checked_add(1)) == Some(act.rev);
            }
            _ => {}
        }
    }
    approved
}

#[test]
fn a_grant_follows_only_the_checked_revision_of_the_same_proposal() {
    let run = RunId(8);
    let mut call = Call {
        act: Act {
            id: 3,
            rev: 2,
            kind: Kind::Outward,
        },
        tool: "write".into(),
        args: r#"{"path":"first"}"#.into(),
    };
    let events = [
        Entry::Question {
            id: QuestionId(1),
            why: QuestionWhy::Permission,
            call_id: "write-3".into(),
            call: call.clone(),
        },
        Entry::QuestionClosed {
            id: QuestionId(1),
            yes: true,
        },
        Entry::Loop(Input::Yes { id: 3, rev: 2 }),
        Entry::Loop(Input::Allowed { id: 3, rev: 2 }),
        Entry::Loop(Input::Checked {
            id: 3,
            found: Found::Not,
        }),
    ];
    let items = events
        .into_iter()
        .enumerate()
        .map(|(i, event)| Item {
            seq: i as u64 + 1,
            revision: 1,
            run,
            at: psys_types::At(0),
            event,
        })
        .collect::<Vec<_>>();
    assert!(renewable(&items[..3], run, &call, 3));
    assert!(!renewable(&items[..4], run, &call, 4));
    call.act.rev = 3;
    assert!(!renewable(&items[..3], run, &call, 3));
    assert!(renewable(&items, run, &call, 4));
    assert!(!renewable(&items, RunId(9), &call, 4));
    call.act.rev = 4;
    assert!(!renewable(&items, run, &call, 4));
    call.act.rev = 3;
    call.args = r#"{"path":"second"}"#.into();
    assert!(!renewable(&items, run, &call, 4));
}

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
        if self.run.acts.get(call.act.id as usize) != Some(&(call.act, Mark::Waiting))
            || items
                .iter()
                .any(|i| matches!(i.event, Entry::QuestionClosed { id, .. } if id == q))
        {
            return Ok(Status::Late);
        }
        let Act { id, rev, .. } = call.act;
        let (yes, event) = match decision {
            Decision::Yes => (true, Input::Yes { id, rev }),
            Decision::No => (false, Input::No { id, rev }),
        };
        let mut entries = vec![Entry::QuestionClosed { id: q, yes }];
        if !yes {
            entries.extend(self.declined(call.act, *why)?);
        }
        self.transition(event, entries).await?;
        Ok(Status::Taken)
    }

    fn declined(&self, act: Act, why: QuestionWhy) -> Result<Vec<Entry>, Error> {
        let (how, text) = match why {
            QuestionWhy::Unknown => (Outcome::Unknown, "The earlier outcome is unknown."),
            QuestionWhy::Permission => (Outcome::Blocked, "Permission denied."),
        };
        self.ordered_slots(vec![], Some((act, how, text)))
    }

    pub(in crate::live) async fn action(&mut self, effect: Do) -> Result<(), Error> {
        match effect {
            Do::Judge(a) => {
                self.settled().await?;
                let (_, call) = self.call(a)?;
                let withheld = call.args == psys_session_journal::MASKED_ARGUMENTS;
                let refusal = if withheld {
                    Some(self.refusal_reason(a))
                } else if call.tool == CODE_TOOL
                    && self.app.parts.scripts.is_some()
                    && !self.app.child
                    && let Err(reason) = script::parse(&call.args)
                {
                    Some(reason)
                } else if (a.kind == Kind::Outward || delegation::may_act(&call))
                    && let Some(workers) = &mut self.workers
                {
                    workers.objection().await
                } else {
                    None
                };
                if let Some(reason) = refusal {
                    let entries =
                        self.ordered_slots(vec![], Some((a, Outcome::Blocked, &reason)))?;
                    let Act { id, rev, .. } = a;
                    // A repeat gets the same feedback. `spins` ends a run of them.
                    let event = if withheld {
                        Input::PolicyDenied { id, rev }
                    } else {
                        Input::Denied { id, rev }
                    };
                    return self.transition(event, entries).await;
                }
                if let Some(advisor) = &self.app.parts.advisor
                    && self.run.acts[a.id as usize].1 == Mark::Proposed
                {
                    let context = self.advice_context()?;
                    if advisor.object(context, &call) {
                        advisor.warn(context, crate::advice::Warning::ToolObjection { act: a.id });
                    }
                }
                let objection = self.outlets().before(&call).await?;
                self.load_tasks()?;
                let items = self.session.items()?;
                let opening = delegation::settings(items)?;
                let child = self.child_offer(&call, opening).await;
                // Only a session with these tools can look after the command.
                let stranded = tasks::detaches(&call)
                    && !opening.grant.tools.iter().any(|tool| tool == tasks::OUTPUT);
                let available = !stranded
                    && opening.tools.iter().any(|t| t.name == call.tool)
                    && opening.grant.tools.contains(&call.tool)
                    && if a.kind == Kind::Child {
                        child.is_ok()
                    } else {
                        self.workers.is_some() && (!self.app.child || self.app.usable(&call.tool))
                    };
                let old_outward = a.kind == Kind::Outward
                    && self
                        .session
                        .proposed(self.session.run(), a.id)
                        .is_none_or(|seq| seq <= self.opened);
                let run = self.session.run();
                let gate = &self.app.parts.gate;
                let who = self.session.key();
                let answered = self.run.acts[a.id as usize].1 == Mark::Answered;
                let approved = answered
                    && confirmed(items, run, &call, if old_outward { self.opened } else { 0 });
                let renewed = old_outward
                    && !approved
                    && matches!(objection, Narrow::NoObjection)
                    && renewable(items, run, &call, self.opened);
                let risk = matches!(a.kind, Kind::Outward | Kind::Child)
                    && risk::uncertain(
                        items,
                        run,
                        &call,
                        child.as_ref().ok().and_then(|c| c.resumed.as_ref()),
                        self.tasks.lost(&call),
                    );
                let decision = if !available || matches!(objection, Narrow::Deny(_)) {
                    Judgment::Denied
                } else if let Some(first) = &opening.parent {
                    if renewed {
                        gate.resume_child(&first.parent, who, run, call)
                    } else if self.app.script.is_some() {
                        gate.decide_program(&first.parent, who, run, call)
                    } else {
                        gate.decide_child(&first.parent, who, run, call)
                    }
                } else if renewed {
                    gate.resume(who, run, call)
                } else {
                    let answer = approved.then(|| Answer::new(who, run, &call));
                    gate.decide(who, run, call, answer.as_ref())
                };
                let (id, rev) = (a.id, a.rev);
                let event = match decision {
                    Judgment::Denied => {
                        let text = match &child {
                            _ if stranded => tasks::STRANDED,
                            _ if available => "Blocked by policy.",
                            Err(why) if a.kind == Kind::Child => why,
                            _ => delegation::UNAVAILABLE,
                        };
                        let entries =
                            self.ordered_slots(vec![], Some((a, Outcome::Blocked, text)))?;
                        return self.transition(Input::Denied { id, rev }, entries).await;
                    }
                    _ if self.run.accepted_risk(a) => Input::Ask { id, rev },
                    _ if risk => Input::Unsure { id, rev },
                    Judgment::Ask => Input::Ask { id, rev },
                    Judgment::Allowed(_)
                        if !approved
                            && !renewed
                            && (answered || old_outward || matches!(objection, Narrow::Ask(_))) =>
                    {
                        Input::Ask { id, rev }
                    }
                    Judgment::Allowed(grant) => {
                        if let Ok(child) = child {
                            // A program is no worker of the product.
                            let carry = (self.app.parts.child_carry.as_ref())
                                .filter(|_| grant.call().tool == delegation::NAME)
                                .and_then(|ask| ask(self.session.key(), grant.call()));
                            return self.authorize_child(grant, child, carry).await;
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
                    let why = if items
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
                    };
                    let id = QuestionId(self.session.read().len() as u64 + 1);
                    self.session
                        .record(Entry::Question {
                            id,
                            call_id,
                            call,
                            why,
                        })
                        .await?;
                }
                if self.app.child {
                    self.refuse_question(a).await?;
                }
                self.settled().await?;
            }
            Do::Spawn(a) if delegation::opens_session(&self.call(a)?.1.tool) => {
                if let Some(mut job) = self.child_job(a)? {
                    // Reconcile an old launch before accepting another prompt.
                    // A live child signals readiness and keeps running in parallel.
                    let (ready, opened) = oneshot::channel();
                    let reopening = job.reopening;
                    job.ready = reopening.then_some(ready);
                    self.launch_child(job);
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
                self.check_storage().await?;
                let grant = self
                    .allowed
                    .remove(&a.id)
                    .ok_or(Error::Invalid("missing authorization"))?;
                let serves = tasks::serves(&grant.call().tool);
                let begun = self
                    .session
                    .begin(vec![grant])
                    .await
                    .map_err(|error| match error {
                        psys_session_journal::Refused::Store(e) => Error::Store(e),
                        _ => Error::Invalid("authorization rejected"),
                    })?
                    .pop()
                    .ok_or(Error::Invalid("missing begin"))?;
                self.check_health()?;
                if serves {
                    return self.serve_task(a, begun.call());
                }
                let preview = self.preview(a)?;
                let question = self.question(a)?;
                let begun = begun.for_outline(question.is_some());
                let w = self
                    .workers
                    .as_mut()
                    .ok_or(Error::Invalid("tools unavailable"))?;
                match w
                    .launch(
                        &mut self.session,
                        begun,
                        &self.app.health,
                        &self.stop.token,
                        preview,
                        question,
                    )
                    .await
                {
                    Ok(None) => {}
                    Ok(Some((receipt, worker))) => self.start_task(a, receipt, worker).await?,
                    Err(LaunchError::Revoked) => w.enqueue_failure(a, ActResult::Blocked),
                    Err(LaunchError::Spawn(reason)) => {
                        self.unstarted.insert(a.id);
                        w.enqueue_failure(a, ActResult::Failed(reason))
                    }
                    Err(LaunchError::Unknown(_)) => w.enqueue_failure(a, ActResult::Unknown),
                    Err(LaunchError::Refused(psys_session_journal::Refused::Store(error))) => {
                        return Err(Error::Store(error));
                    }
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
                    .as_mut()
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
                        from: vec![],
                        gaps: Vec::new(),
                        repeats: Vec::new(),
                        files: Vec::new(),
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
                            from: vec![],
                            gaps: Vec::new(),
                            repeats: Vec::new(),
                            files: Vec::new(),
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
