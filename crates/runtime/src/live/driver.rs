// SPDX-License-Identifier: AGPL-3.0-only
use super::{stream::Report, workers::Workers, *};
use crate::host::session::SessionOutlets;
use psys_loop::{Do, Event as Input, Run, State, Why};
use psys_session_journal::Session;
use psys_types::{ActResult, Cancel, ChildHow, ChildSettled, Entry, QuestionWhy};
use std::{
    collections::{HashMap, VecDeque},
    future::pending,
    time::Duration,
};
use tokio::{
    task::JoinHandle,
    time::{Instant, sleep_until},
};

pub(super) struct Driver {
    pub(super) app: Icarus,
    pub(super) session: Session<Journal>,
    pub(super) journal: Journal,
    /// Byte boundaries before the instruction plugs contributed.
    pub(super) caller: [usize; 2],
    pub(super) run: Run,
    pub(super) opened: u64,
    pub(super) feed: Feed,
    pub(super) active: bool,
    pub(super) deferred: Option<opening::Deferred>,
    /// A previously committed end and the workers still to probe before release.
    pub(super) held: Option<Vec<Module>>,
    pub(super) workers: Option<Workers>,
    pub(super) children: child::Group,
    pub(super) tasks: tasks::Tasks,
    pub(super) timeout: Duration,
    pub(super) cancel: Cancel,
    // Unlike a model attempt, this signal survives timeouts and ordinary cuts.
    pub(super) stop: Arc<StopSignal>,
    pub(super) queue: VecDeque<Do>,
    pub(super) inbox: commands::Inbox,
    pub(super) flight: Option<JoinHandle<Report>>,
    /// The running program of a child session without a model.
    pub(super) program: Option<script::Program>,
    /// Calls that ended before any tool took them.
    pub(super) unstarted: std::collections::HashSet<u64>,
    // Keep Stop before Used and Gone even if the report wins select.
    pub(super) cut_receipt: Option<psys_types::Receipt>,
    pub(super) summary: Option<compact::Summary>,
    /// The next summary, prepared while the conversation goes on.
    pub(super) early: Option<compact::Early>,
    /// Scores for the turns that the next cut replaces.
    pub(super) quotes: Option<compact::Quotes>,
    /// What the parent of a child session has withdrawn.
    pub(super) parent_filter: Option<psys_session_journal::WithdrawalFilter>,
    /// A request that has no room left and waits for `early`.
    pub(super) waiting: Option<u64>,
    /// The person asked for a summary before the next answer, with this focus.
    pub(super) compact: Option<String>,
    pub(super) wake: Option<(Instant, u64)>,
    pub(super) answer: Option<String>,
    /// The last known reason why a child's own connection failed.
    pub(super) trouble: Option<&'static str>,
    /// Indexed by act id, never by a reusable provider call id.
    /// Why the answer that proposed a call made it unusable.
    pub(super) refused: HashMap<u64, &'static str>,
    pub(super) allowed: HashMap<u64, psys_permission::Allowed>,
    pub(super) projector: events::Projector,
    pub(super) published: u64,
    pub(super) delay: u64,
    pub(super) closing: bool,
    pub(super) notices: Option<Notices>,
    /// The journal up to here has been searched for uncertain acts.
    pub(super) told: u64,
    /// The plugs know that the last stop is not certain. Checking again tells them only once it is.
    pub(super) unsure: bool,
    /// Why the run last came to rest with work still open.
    pub(super) rest: Option<rest::Rest>,
    /// How many withdrawn sources the last completed rewrite covered.
    pub(super) purged: usize,
    /// Held while the run goes on, so that background work stays out of its way.
    pub(super) first: Option<crate::host::line::Person>,
}

/// What the plugs still have to hear about the end of a run.
#[derive(Default)]
pub(super) struct Notices {
    children: Vec<psys_types::ChildStarted>,
    /// Set after a stop. False while something may still be at work.
    stopped: Option<bool>,
    ended: Option<String>,
}
impl Driver {
    pub(super) fn advice_context(&self) -> Result<crate::advice::Context<'_>, Error> {
        Ok(crate::advice::Context {
            session: self.session.key(),
            run: self.session.run(),
            through: self.session.items()?.last().map_or(0, |item| item.seq),
        })
    }

    pub(super) fn outlets(&mut self) -> SessionOutlets<'_, Journal> {
        SessionOutlets {
            session: &mut self.session,
            plugs: &self.app.parts.plugs,
            cancel: &self.stop.token,
        }
    }
    // A queued stop can reject proposals, but must not suppress notification
    // of a durable outcome (including a previous, unconfirmed stop).
    pub(super) fn notifications(&mut self) -> SessionOutlets<'_, Journal> {
        SessionOutlets {
            session: &mut self.session,
            plugs: &self.app.parts.plugs,
            cancel: &self.cancel,
        }
    }
    pub(super) fn failure(&self, text: String) {
        self.feed
            .transient(self.session.run(), EventKind::Failure(text))
    }
    pub(super) fn publish(&mut self) -> Result<(), Error> {
        let items = self.session.items()?;
        self.feed.follow(items);
        let latest = self.session.read().len() as u64;
        if let Some(parent) = &self.feed.parent {
            for item in items[items.partition_point(|i| i.seq <= self.published)..].iter() {
                if let Entry::Used(receipt) = &item.event {
                    parent.feed.transient(
                        parent.run,
                        EventKind::ChildUsed {
                            child: parent.child.clone(),
                            run: item.run,
                            seq: item.seq,
                            receipt: receipt.clone(),
                        },
                    );
                }
            }
            for event in self.projector.advance(items, self.session.read()) {
                if event.seq.is_some_and(|n| n > self.published)
                    && let Some(tool) = match event.kind {
                        EventKind::ToolStarted { call, .. } => Some(Some(call.tool)),
                        EventKind::ToolEnded { .. } => Some(None),
                        _ => None,
                    }
                {
                    parent.feed.transient(
                        parent.run,
                        EventKind::ChildActivity {
                            child: parent.child.clone(),
                            call_id: parent.call_id.clone(),
                            tool,
                        },
                    );
                }
            }
            // Stays at the maximum until opening is finished.
            self.published = self.published.max(latest);
        } else if latest > self.published {
            for event in self.projector.advance(items, self.session.read()) {
                if event.seq.is_none_or(|n| n <= self.published) {
                    continue;
                }
                if matches!(event.kind, EventKind::Progress { .. }) {
                    // Words of the model never follow a halt of a required part.
                    let feed = &self.feed;
                    self.app.health.release(|| {
                        feed.push(event);
                        Some(())
                    });
                } else {
                    self.feed.push(event)
                }
            }
            self.published = latest;
        }
        Ok(())
    }
    pub(super) async fn input(&mut self, e: Input) -> Result<(), Error> {
        self.transition(e, Vec::new()).await
    }

    // A reply without its reducer input would be replayed as unfinished work.
    pub(super) async fn transition(
        &mut self,
        e: Input,
        mut entries: Vec<Entry>,
    ) -> Result<(), Error> {
        let mut next = self.run.clone();
        if matches!(e, Input::Answered { .. } | Input::Called { .. }) {
            let items = self.session.items()?;
            replay::acknowledge(
                &mut next,
                &e,
                items.iter().filter_map(|i| match i.event {
                    Entry::Placed(id) if i.run == self.session.run() => Some(id),
                    _ => None,
                }),
            );
        }
        let effects = next.on(e.clone());
        // Stop signals precede the write. A checkpoint instead persists its
        // crash count before attempting another cancellation.
        if matches!(effects.first(), Some(Do::Cut(_))) && !matches!(e, Input::Said { .. }) {
            self.cancel.cancel();
            if let Some(w) = &mut self.workers {
                w.signal()
            }
        }
        if effects
            .iter()
            .any(|d| matches!(d, Do::Write | Do::Checkpoint(_)))
            && !matches!(e, Input::Said { .. })
        {
            let question = match e {
                Input::Ask { .. } => Some(QuestionWhy::Permission),
                Input::Checked {
                    found: psys_loop::Found::CannotTell,
                    ..
                } => Some(QuestionWhy::Unknown),
                _ => None,
            };
            let retry = matches!(e, Input::Failed { .. })
                && effects.iter().any(|d| matches!(d, Do::WakeLater { .. }));
            entries.push(Entry::Loop(e));
            // Revival re-arms the timer from the marker following Failed.
            if retry {
                entries.push(Entry::Retrying {
                    after_ms: self.delay,
                    reason: "temporary model failure".into(),
                });
            }
            // PowerOn reissues previously recorded questions. Only a new
            // decision creates a question, with the revision chosen by on().
            if let Some(why) = question
                && let Some(Do::AskPerson(act)) =
                    effects.iter().find(|d| matches!(d, Do::AskPerson(_)))
            {
                let prior = self.run.acts[act.id as usize].0;
                let (call_id, mut call) = self.call(prior)?;
                call.act = *act;
                entries.push(Entry::Question {
                    id: QuestionId((self.session.read().len() + entries.len()) as u64 + 1),
                    call_id,
                    call,
                    why,
                });
            }
        }
        if let Err(err) = self.session.record_batch(entries).await {
            if effects
                .iter()
                .any(|d| matches!(d, Do::Cut(_) | Do::Checkpoint(_)))
            {
                self.cut().await?;
            }
            return Err(err.into());
        }
        self.run = next;
        self.queue.extend(effects);
        Ok(())
    }
    pub(super) async fn cut(&mut self) -> Result<bool, Error> {
        self.summary = None;
        self.waiting = None;
        self.cancel.cancel();
        let sure = match &mut self.workers {
            Some(w) => w.cut().await,
            None => true,
        };
        self.cancel = Cancel::default();
        if let Some(task) = self.flight.take() {
            self.cut_receipt = task
                .await
                .map_err(|_| Error::Unavailable(Module::Icarus))?
                .receipt;
        }
        if let Some(receipt) = self.cut_receipt.take() {
            self.session.record(Entry::Used(Box::new(receipt))).await?;
        }
        self.program = None;
        Ok(sure)
    }
    pub(super) async fn effects(&mut self) -> Result<(), Error> {
        while let Some(effect) = self.queue.pop_front() {
            self.check_health()?;
            // Leave cuts, reconciliation and already-started writes intact.
            if self.stop.token.is_cancelled()
                && matches!(
                    effect,
                    Do::Prepare { .. }
                        | Do::CallModel { .. }
                        | Do::Compact { .. }
                        | Do::Judge(_)
                        | Do::Run(_)
                        | Do::Spawn(_)
                )
            {
                continue;
            }
            match effect {
                Do::Write | Do::TellStopped | Do::ReturnUnread { .. } => {}
                Do::Prepare { attempt } => self.prepare(attempt).await?,
                Do::CallModel { attempt } => self.send(attempt).await?,
                Do::Cut(_) | Do::Checkpoint(_) => {
                    let cut = match effect {
                        Do::Cut(n) => n,
                        Do::Checkpoint(s) => s.cut(),
                        _ => unreachable!(),
                    };
                    let sure = self.cut().await?;
                    if !sure
                        && !matches!(self.run.state, State::Stopping | State::Reviving)
                        && self.run.why != Why::StillRunning
                    {
                        return Err(Error::Failure("worker termination unconfirmed".into()));
                    }
                    let mut stopped = self
                        .workers
                        .as_mut()
                        .map(Workers::drain_stopped)
                        .unwrap_or_default();
                    if self.run.interrupting() {
                        if !sure && let Some(workers) = &mut self.workers {
                            let acts = stopped.iter().map(|(act, _)| *act).collect::<Vec<_>>();
                            workers.guard_unconfirmed(&mut self.session, &acts).await?;
                        }
                        self.interrupted_output(&mut stopped, sure).await?;
                    }
                    let hold = self.keep_files(&mut stopped).await?;
                    let entries = self.complete_slots(stopped)?;
                    self.transition(Input::Gone { cut, sure }, entries).await?;
                    if let Some(hold) = hold {
                        hold.commit();
                    }
                }
                Do::WakeLater { attempt } => {
                    self.wake = Some((Instant::now() + Duration::from_millis(self.delay), attempt));
                }
                Do::ReportFailure { .. } => self.failure("model call failed while waiting".into()),
                Do::Compact { attempt } => self.recover_length(attempt).await?,
                other => self.action(other).await?,
            }
        }
        if self.active {
            self.note_rest().await?;
        }
        if self.active && self.run.state == State::Ended {
            if let Some(advisor) = &self.app.parts.advisor
                && matches!(
                    self.run.why,
                    Why::CutOff
                        | Why::ModelFailed
                        | Why::MalformedStream
                        | Why::LocalPolicyBlock
                        | Why::KeepsDying
                        | Why::Limit
                )
            {
                let context = self.advice_context()?;
                let why = self.run.why;
                let score = advisor.stop_score(context, why).filter(|v| *v <= 100);
                advisor.warn(
                    context,
                    crate::advice::Warning::UnexpectedStop { why, score },
                );
            }
            self.stop_children().await?;
            if self.app.child {
                // Nobody could look after them once this session has ended.
                self.stop_tasks().await?;
            }
            // Leave the journal open for recovery. An Ended entry would
            // bypass launch reconciliation on the next child opening.
            if !self.children.unconfirmed.is_empty()
                || self.app.child && self.workers.as_ref().is_some_and(Workers::unconfirmed)
            {
                self.active = false;
                self.compact = None;
                self.wake = None;
                let news = self.stopped() && !self.unsure;
                self.unsure |= news;
                self.notices = Some(Notices {
                    stopped: news.then_some(false),
                    ..Default::default()
                });
                return self.tell().await;
            }
            let mut entries = self.complete_slots(vec![])?;
            // A child settlement is itself the parent's result. Keep the
            // start order and consume only settlements in this run, even
            // when a provider reuses a call ID in a later answer.
            let mut children = Vec::new();
            for item in self
                .session
                .items()?
                .iter()
                .filter(|i| i.run == self.session.run())
            {
                match &item.event {
                    Entry::ChildStarted(start) => children.push(start.clone()),
                    Entry::ChildSettled(end) => children.retain(|c| c.call_id != end.call_id),
                    _ => {}
                }
            }
            entries.extend(children.iter().map(|child| {
                Entry::ChildSettled(ChildSettled {
                    call_id: child.call_id.clone(),
                    how: ChildHow::Unknown,
                    result: "The child outcome is unknown.".into(),
                })
            }));
            let items = self.session.items()?;
            children.retain(|start| !crate::children::receipt::runs_code(items, start));
            let mut why = if self.app.child {
                child::reason(self.run.why).into()
            } else {
                format!("{:?}", self.run.why)
            };
            let mut answer = if self.run.why == Why::Answer {
                self.answer.take()
            } else if let Some(link) = &self.app.link
                && matches!(self.run.why, Why::ModelFailed | Why::MalformedStream)
            {
                let why = self.trouble.unwrap_or("Its model did not answer.");
                Some(format!(
                    "The child's connection {} failed. {why}",
                    link.name
                ))
            } else {
                None
            };
            if self.app.child && self.app.parts.external_tool.is_some() && self.app.hands.is_some()
            {
                let (reason, receipts) = crate::children::worker::settlement(self.session.items()?);
                // Provider truncation ends the model response, not the worker.
                // User stops still suppress success and unknown effects always win.
                if matches!(
                    self.run.why,
                    Why::Answer
                        | Why::ModelFailed
                        | Why::MalformedStream
                        | Why::LocalPolicyBlock
                        | Why::Limit
                        | Why::CutOff
                ) || reason == "unknown"
                {
                    why = reason.into();
                    answer = receipts;
                }
            }
            if self.app.script.is_some() {
                (why, answer) = self.script_end(&why, answer)?;
            }
            if let (Some(advisor), Some(text)) = (&self.app.parts.advisor, &answer) {
                let context = self.advice_context()?;
                let evidence = crate::advice::results(
                    self.session.items()?,
                    context.run,
                    self.app.parts.classify,
                );
                if advisor
                    .assess(context, text, &evidence)
                    .recheck(text, &evidence)
                {
                    advisor.warn(context, crate::advice::Warning::RecheckAnswer);
                }
            }
            entries.push(Entry::Ended {
                why: why.clone(),
                answer,
            });
            self.save_end(entries).await?;
            self.active = false;
            self.compact = None;
            self.wake = None;
            self.unsure = self.run.why == Why::StillRunning;
            self.notices = Some(Notices {
                children,
                stopped: self.stopped().then_some(self.run.why == Why::Stopped),
                ended: Some(why),
            });
        }
        self.tell().await
    }

    /// A stop that was not certain has become so without another end of the run.
    pub(super) async fn tell_confirmed(&mut self) -> Result<(), Error> {
        if std::mem::take(&mut self.unsure) {
            self.notices = Some(Notices {
                stopped: Some(true),
                ..Default::default()
            });
            self.tell().await?;
        }
        Ok(())
    }

    fn stopped(&self) -> bool {
        matches!(self.run.why, Why::Stopped | Why::StillRunning)
    }

    // A stopped tree proves termination, not whether an outward effect
    // occurred. Keep its output across the durable Gone -> Check boundary.
    async fn interrupted_output(
        &mut self,
        stopped: &mut Vec<(Act, ActResult)>,
        sure: bool,
    ) -> Result<(), Error> {
        if let Some(index) = stopped.iter().position(|(a, _)| a.kind == Kind::Outward) {
            let text = match &mut stopped[index].1 {
                // finish won the race. Let complete_slots record the original
                // result alongside Gone.
                ActResult::Blocked
                | ActResult::Completed(_)
                | ActResult::Quoted { .. }
                | ActResult::Attached { .. }
                | ActResult::Failed(_) => {
                    return Ok(());
                }
                ActResult::Stopped { text, .. } => std::mem::take(text),
                ActResult::Unknown | ActResult::Interrupted => String::new(),
            };
            let (act, _) = stopped.remove(index);
            if sure {
                workers::save_output(&mut self.session, act.id, &text).await?;
            } else {
                stopped.push((act, ActResult::Stopped { gone: false, text }));
            }
        }
        Ok(())
    }
    // Everything told here is already durable. A crash loses the notice only.
    async fn tell(&mut self) -> Result<(), Error> {
        // Finish stop and end notifications before readers see Ended, even
        // when the next run follows a previously unconfirmed stop.
        if self.app.child || self.notices.as_ref().is_none_or(|n| n.ended.is_none()) {
            self.publish()?;
        }
        let result = self.deliver_notices().await;
        // A failure to record a plug error cannot undo a durable end.
        self.publish()?;
        result
    }

    async fn deliver_notices(&mut self) -> Result<(), Error> {
        if self.published == u64::MAX && !self.app.child {
            // Opening is not finished. `run` tells what came up in it.
            return Ok(());
        }
        for (id, call) in self.uncertain_acts()? {
            self.notifications().uncertain(id, call).await?;
        }
        if self.app.child {
            // The parent tells how its child ended.
            self.notices = None;
            return Ok(());
        }
        if let Some(notices) = self.notices.take() {
            for child in notices.children {
                self.notifications()
                    .child_ended(child.child.name, psys_types::How::Unknown, child.carry)
                    .await?;
            }
            if let Some(confirmed) = notices.stopped {
                self.notifications().stopped(confirmed).await?;
            }
            if let Some(why) = notices.ended {
                self.notifications().ended(why).await?;
            }
        }
        Ok(())
    }
    // Even a request with no memory notes depends on its original seat.
    // Check again after a long model call or permission wait, before release.
    pub(super) async fn check_storage(&mut self) -> Result<(), Error> {
        self.check_health()?;
        if let Some(seat) = self.storage(self.stop.token.clone()) {
            let unavailable = || seat.cause(Error::Unavailable(Module::Mnemosyne));
            tokio::time::timeout(Duration::from_secs(5), seat.fallen_since(0, 1))
                .await
                .map_err(|_| unavailable())?
                .map_err(|_| unavailable())?;
        }
        self.check_health()
    }

    /// The writer gave up a wait because of a stop that is still queued.
    pub(super) fn stopping(&self, error: &Error) -> bool {
        self.stop.token.is_cancelled() && *error == super::forget::stopped()
    }

    pub(super) fn check_health(&self) -> Result<(), Error> {
        match self.app.health.cause() {
            Some(module) => Err(Error::Unavailable(module)),
            None => Ok(()),
        }
    }

    pub(super) async fn run(&mut self, rx: mpsc::UnboundedReceiver<Queued>) -> Result<(), Error> {
        self.inbox.incoming = Some(rx);
        let result = self.drive().await;
        let inbox = std::mem::take(&mut self.inbox);
        let part = match &result {
            Err(Error::Unavailable(part)) => part.clone(),
            Err(Error::Store(_)) => Module::Mnemosyne,
            _ => return result,
        };
        // Name the cause before the commands close. A worker whose report is
        // dropped names a cause of its own, and the first one wins.
        self.app.health.stop(part);
        drop(inbox);
        // An interrupted end is still private, even if its last write
        // succeeded and the store could not confirm the outcome.
        if !self.active || self.run.state != State::Ended {
            self.publish().ok();
        }
        self.cancel.cancel();
        if let Some(workers) = &mut self.workers {
            workers.signal();
        }
        self.tasks.signal();
        // A failed journal write may have committed. Never append to that
        // writer again. Reopening reconciles all outstanding launch receipts.
        if matches!(result, Err(Error::Store(_))) {
            if let Some(task) = self.flight.take() {
                task.abort();
            }
            // Dropping it cancels the call.
            self.early = None;
            self.tasks.abandon().await;
        } else {
            if !self.app.child
                && let Some(worker) = self.app.health.exhausted()
            {
                self.worker_progress(worker, false).await?;
            }
            self.stop_tasks().await?;
            self.end_early().await?;
            if self.cut().await? && self.active && self.deferred.is_none() {
                self.session.note("parked").await?;
            }
        }
        result
    }

    /// The person's work goes first from its start to its end, except while it only waits for
    /// the person.
    fn go_first(&mut self) {
        if !self.active || self.run.state == State::Parked {
            self.first = None;
        } else if self.first.is_none() {
            self.first = Some(self.app.parts.line.person());
        }
    }

    async fn drive(&mut self) -> Result<(), Error> {
        // Host permission and worker repair are independent. Neither can
        // release the other, even when a probe arrives before the first command.
        while self.deferred.is_some() || self.needs_repair() {
            tokio::select! {
                biased;
                module = self.app.health.stopped() => return Err(Error::Unavailable(module)),
                command = self.inbox.next() => self.command(command).await?,
            }
            if self.closing {
                return Ok(());
            }
        }
        self.tell().await?;
        loop {
            self.check_health()?;
            self.go_first();
            if let Err(error) = self.effects().await {
                if self.stopping(&error) {
                    // Drain any remaining effects under the old signal before
                    // accepting the next one. A failed append is still fatal.
                    continue;
                }
                return Err(error);
            }
            self.go_first();
            if self.closing || self.app.child && !self.active {
                self.end_early().await?;
                return Ok(());
            }
            // Drain up to the queued Stop in FIFO order. Its normal cut owns
            // the in-flight receipt and any outstanding workers.
            if self.stop.token.is_cancelled() {
                let command = self.inbox.next().await;
                self.command(command).await?;
                continue;
            }
            tokio::select! {
                module = self.app.health.stopped() => return Err(Error::Unavailable(module)),
                child=self.children.next()=>self.collect_child(child?, false).await?,
                command=self.inbox.next()=>self.command(command).await?,
                report=async{match &mut self.flight{Some(task)=>task.await,None=>pending().await}}=>{
                    self.flight=None;
                    let report = report.map_err(|_| Error::Unavailable(Module::Icarus))?;
                    if let Err(error) = self.returned(report).await && !self.stopping(&error) {
                        return Err(error);
                    }
                },
                report=async{match &mut self.early{Some(early)=>early.finished().await,None=>pending().await}}=>self.prepared(report).await?,
                (index,result)=self.tasks.next()=>{self.task_ended(index,result).await?;}
                (act,result)=async{match &mut self.workers{Some(w)=>w.finished().await,None=>pending::<(Act,ActResult)>().await}}=>self.finished(act,result).await?,
                attempt=async{match self.wake{Some((at,n))=>{sleep_until(at).await;n},None=>pending().await}}=>{
                    self.wake=None;
                    self.input(Input::Wake{attempt}).await?;
                }
            }
        }
    }
}
