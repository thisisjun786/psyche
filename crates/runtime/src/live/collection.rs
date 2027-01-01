// SPDX-License-Identifier: AGPL-3.0-only
use super::{
    child::{Completion, Job},
    delegation::{opens_session, settings},
    driver::Driver,
    *,
};
use crate::children::script::{self, CODE_TOOL};
use crate::children::{Action, WorkerSpec, receipt};
use psys_loop::Event as Input;
use psys_types::{ChildHow, ChildSettled, Entry, Item};
use std::io;

impl Driver {
    pub(super) fn launch_child(&mut self, job: child::Job) {
        let mut app = self.app.clone();
        app.above = self.workers.as_ref().map(workers::Workers::left);
        self.children.launch(app, job);
    }

    // Resolve an act against its own proposal. Providers may reuse an ID
    // after a previous answer has been settled.
    pub(super) fn child_job(&self, act: Act) -> Result<Option<Job>, Error> {
        let (id, call) = self.call(act)?;
        let items = self.session.items()?;
        let run = self.session.run();
        let proposal = self
            .session
            .proposed(run, act.id)
            .ok_or(Error::Invalid("missing child proposal"))?;
        let mut start = None;
        for item in items.iter().filter(|i| i.run == run && i.seq > proposal) {
            match &item.event {
                Entry::ChildStarted(c) if c.call_id == id => start = Some((c, item.at, item.seq)),
                Entry::ChildSettled(c) if c.call_id == id => return Ok(None),
                _ => {}
            }
        }
        let (start, at, seq) = start.ok_or(Error::Invalid("missing child start"))?;
        if call.tool == CODE_TOOL {
            return self.script_job(act, start, (at, seq), &call).map(Some);
        }
        let task =
            WorkerSpec::parse(&call.args).ok_or(Error::Invalid("invalid child arguments"))?;
        // The calls this child served, this one last. Its opening names the first.
        let mut served = receipt::served(items);
        served.retain(|call| call.seq <= seq && call.start.child == start.child);
        let origin = served
            .first()
            .ok_or(Error::Invalid("missing child start"))?;
        // Recompute on revival as well. A child can outlive withdrawal of
        // a line copied into its task. Only pass source IDs across sessions.
        let sources = served
            .iter()
            .map(|call| {
                let Some(spec) = &call.spec else {
                    return Vec::new();
                };
                let told = call.start.brief.as_deref().unwrap_or(&spec.task);
                let cited = call.context.iter().filter_map(|i| {
                    let Entry::Words(m) = &i.event else {
                        return None;
                    };
                    (!psys_session_journal::quotes(told, [m.text.as_str()]).is_empty())
                        .then(|| self.session.line_source(i, 0))
                });
                cited.collect()
            })
            .collect();
        let mut opening = opening::current(settings(items)?, items);
        // A dedicated kit replaces the shared caller prefix. Parent plug
        // contributions and the parent's session tail never cross this boundary.
        // A kit that the product no longer has leaves the recorded opening, which
        // the child keeps when it opens again.
        let kit = origin.spec.as_ref().and_then(|spec| spec.kit.as_ref());
        let worker = kit
            .and_then(|kit| self.app.parts.kit_workers.get(kit))
            .or(self.app.parts.worker.as_ref());
        opening.fixed = match worker {
            Some(worker) => worker.fixed.clone(),
            None => opening
                .fixed
                .get(..self.caller[0])
                .ok_or(Error::Invalid("invalid instruction boundary"))?
                .into(),
        };
        opening.tail = String::new();
        opening.parent = Some(origin.start.first(self.session.key()));
        opening.affinity = start.child.clone();
        opening.grant = start.grant.clone();
        opening
            .tools
            .retain(|t| opening.grant.tools.contains(&t.name) && !opens_session(&t.name));
        opening.shape = None;
        // The parent can move to another connection later. Summaries of the child
        // stay on the one it began beside.
        let then = items.partition_point(|item| item.seq <= origin.seq);
        let home = opening::current(settings(items)?, &items[..then]).format;
        let mut link = None;
        // The start recorded the choice, so a restart never makes another.
        if let Some(route) = &start.route {
            opening.format = route.format;
            opening.model.clone_from(&route.model);
            opening.effort.clone_from(&route.effort);
            opening.thinking.clone_from(&route.thinking);
            link = route.connection.as_ref().map(|name| Link {
                name: name.clone(),
                connection: self.child_connection(route).unwrap_or_else(|why| {
                    crate::children::ChildConnection {
                        model: Arc::new(crate::children::spec::Gone(why)),
                        window: None,
                    }
                }),
                home,
            });
        }
        Ok(Some(Job {
            stop: self.stop.child(),
            reopening: seq <= self.opened && !start.grant.tools.is_empty(),
            ready: None,
            act,
            start: start.clone(),
            opening,
            link,
            dedicated: worker.is_some(),
            kit: kit.is_some(),
            task: match &start.brief {
                Some(brief) => task.preface() + brief,
                None => task.prompt(),
            },
            script: None,
            origin: Default::default(),
            sources,
            parent_filter: self.session.withdrawal_filter(),
            expires: at.0.saturating_add(start.grant.limits.effective().ms),
            book: self.children_book(items)?,
            feed: self.feed.child(
                self.session.run(),
                start.call_id.clone(),
                start.child.clone(),
            ),
        }))
    }

    // The program carries no instructions, notes or model hints with it.
    fn script_job(
        &self,
        act: Act,
        start: &psys_types::ChildStarted,
        (at, seq): (psys_types::At, u64),
        call: &psys_types::Call,
    ) -> Result<Job, Error> {
        let items = self.session.items()?;
        let code = script::parse(&call.args).map_err(|_| Error::Invalid("invalid program"))?;
        let mut opening = opening::current(settings(items)?, items);
        opening.fixed = String::new();
        opening.tail = String::new();
        opening.parent = Some(start.first(self.session.key()));
        opening.affinity = start.child.clone();
        opening.grant = start.grant.clone();
        opening
            .tools
            .retain(|t| opening.grant.tools.contains(&t.name) && !opens_session(&t.name));
        opening.shape = None;
        Ok(Job {
            stop: self.stop.child(),
            reopening: seq <= self.opened && !start.grant.tools.is_empty(),
            ready: None,
            act,
            start: start.clone(),
            opening,
            link: None,
            dedicated: true,
            kit: true,
            script: Some(code.as_str().into()),
            origin: self.origin(seq)?,
            task: code,
            sources: Vec::new(),
            parent_filter: self.session.withdrawal_filter(),
            expires: at.0.saturating_add(start.grant.limits.effective().ms),
            book: self.children_book(items)?,
            feed: self.feed.child(
                self.session.run(),
                start.call_id.clone(),
                start.child.clone(),
            ),
        })
    }

    // A stopped parent can reopen without a Spawn effect. Reconcile every
    // dedicated session, including workers left behind by a dead driver.
    pub(super) async fn stop_children(&mut self) -> Result<(), Error> {
        self.children.signal();
        for (act, _) in self.run.acts.clone() {
            if act.kind == Kind::Child
                && !self.children.unconfirmed.contains(&act)
                && opens_session(&self.call(act)?.1.tool)
                && self.was_started(act)?
                && let Some(job) = self.child_job(act)?
            {
                self.launch_child(job);
            }
        }
        for done in self.children.stop().await? {
            self.collect_child(done, true).await?;
        }
        Ok(())
    }

    fn was_started(&self, act: Act) -> Result<bool, Error> {
        let (id, _) = self.call(act)?;
        let run = self.session.run();
        let seq = self
            .session
            .proposed(run, act.id)
            .ok_or(Error::Invalid("missing proposal"))?;
        Ok(self.session.items()?.iter().any(|i| {
            i.run == run
                && i.seq > seq
                && matches!(&i.event, Entry::ChildStarted(c) if c.call_id == id)
        }))
    }

    pub(super) async fn collect_child(
        &mut self,
        done: Completion,
        stopping: bool,
    ) -> Result<(), Error> {
        let Completion { act, start, items } = done;
        // A required failure leaves the launch open for recovery and must
        // reach the parent even when the child uses an external worker.
        if let Err(error @ (Error::Unavailable(_) | Error::Store(_))) = items {
            return Err(error);
        }
        // Keep the original launch pending across reopen and repeated stops.
        // A missing external journal or termination proof cannot be settled
        // as an ordinary unknown answer: that would lose the next recheck.
        let pending = match &items {
            Ok(Some(items)) => !items.iter().any(|i| matches!(i.event, Entry::Ended { .. })),
            // A host stopping before recovery needs the original child key
            // for subsequent checks until its worker is confirmed gone.
            Ok(None) if stopping && !self.app.parts.auto_resume => true,
            Ok(None) | Err(_) => {
                self.app.parts.external_tool.is_some() && !start.grant.tools.is_empty()
            }
        };
        if pending {
            self.children.unconfirmed.push(act);
            if !stopping {
                self.input(Input::Stop).await?;
            }
            return Ok(());
        }
        let delivered = match items {
            Ok(Some(items)) => self.deliver_child(act, &start, items, stopping).await?,
            Err(_) if stopping && !start.grant.tools.is_empty() => {
                self.children.unconfirmed.push(act);
                return Ok(());
            }
            Ok(None) | Err(_) => {
                let unresolved = items.is_ok();
                if unresolved && stopping && self.run.why == psys_loop::Why::Stopped {
                    self.run.why = psys_loop::Why::StillRunning;
                }
                let end = ChildSettled {
                    call_id: start.call_id.clone(),
                    how: ChildHow::Unknown,
                    result: if unresolved {
                        "The child outcome is unknown. The child's command may still be running."
                            .into()
                    } else if stopping {
                        String::new()
                    } else {
                        "The child outcome is unknown.".into()
                    },
                };
                self.save_child(act, Entry::ChildSettled(end.clone()), stopping)
                    .await?;
                Action::Delivered(end)
            }
        };
        // Nobody delegated the work of a program.
        if !receipt::runs_code(self.session.items()?, &start)
            && let Some(note) = delivered.notification(self.session.key(), &start)
        {
            self.notifications()
                .child_ended(note.child, note.how, note.carry)
                .await?;
        }
        Ok(())
    }

    async fn save_child(&mut self, act: Act, entry: Entry, stopping: bool) -> Result<Item, Error> {
        if stopping {
            return Ok(self.session.record(entry).await?);
        }
        self.transition(Input::ChildDone { id: act.id }, vec![entry])
            .await?;
        self.session
            .items()?
            .iter()
            .rev()
            .find(|i| matches!(i.event, Entry::ChildSettled(_)))
            .cloned()
            .ok_or(Error::Invalid("missing child receipt"))
    }

    async fn deliver_child(
        &mut self,
        act: Act,
        start: &psys_types::ChildStarted,
        items: Vec<Item>,
        stopping: bool,
    ) -> Result<Action, Error> {
        let mut book = self.children_book(self.session.items()?)?;
        let start = start.clone();
        // The protocol takes a synchronous writer. Keep the async session
        // on its owner and return the actual receipt to the callback.
        let (send, receive) = oneshot::channel();
        let (reply, receipt) = oneshot::channel();
        let worker = tokio::task::spawn_blocking(move || {
            book.revive(
                &start.call_id,
                &start.child,
                &items,
                |_| Err(io::Error::other("missing child journal")),
                |entry| {
                    send.send(entry)
                        .map_err(|_| io::Error::other("parent closed"))?;
                    receipt
                        .blocking_recv()
                        .map_err(|_| io::Error::other("settlement failed"))
                },
            )
        });
        if let Ok(entry) = receive.await {
            let saved = self.save_child(act, entry, stopping).await?;
            reply
                .send(saved)
                .map_err(|_| Error::Invalid("child receipt lost"))?;
        }
        match worker.await {
            Ok(Ok(action @ Action::Delivered(_))) => Ok(action),
            _ => Err(Error::Invalid("child did not end")),
        }
    }
}
