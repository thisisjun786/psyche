// SPDX-License-Identifier: AGPL-3.0-only
use psys_outlets::store::StoreError;
use psys_session_journal::{
    Begun, Session, Store,
    tools::{Effect, Identity, LaunchError, Launched, Reopened, Running, Tools},
};
use psys_types::{Act, ActResult, Entry, Item, Json, RunId, SessionKey, events::Event};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    future::pending,
    sync::{Arc, Mutex},
};
use tokio::{sync::oneshot, task::JoinHandle};

// The journal owns the single-use release capability. Check health at
// delivery, after both tool preparation and the durable receipt write.
struct Gated<'a>(&'a dyn Tools, &'a crate::RunHealth);
struct PendingGate(
    Box<dyn psys_session_journal::tools::Pending>,
    crate::RunHealth,
);

impl psys_session_journal::tools::Pending for PendingGate {
    fn final_call(&self) -> Option<&psys_types::Call> {
        self.0.final_call()
    }

    fn identity(&self) -> Identity {
        self.0.identity()
    }

    fn release(
        self: Box<Self>,
        permit: psys_session_journal::tools::Release<'_>,
    ) -> Option<Box<dyn psys_session_journal::tools::Running>> {
        let Self(pending, health) = *self;
        health.release(|| pending.release(permit))
    }
}

impl Tools for Gated<'_> {
    fn prerequisites(&self, begun: &Begun) -> Option<Vec<u64>> {
        self.0.prerequisites(begun)
    }

    fn launch(
        &self,
        begun: Begun,
    ) -> super::BoxFuture<'_, Result<Box<dyn psys_session_journal::tools::Pending>, String>> {
        Box::pin(async move {
            let pending = tokio::select! {
                biased;
                module = self.1.stopped() => return Err(module.cause().into()),
                pending = self.0.launch(begun) => pending?,
            };
            Ok(Box::new(PendingGate(pending, self.1.clone()))
                as Box<dyn psys_session_journal::tools::Pending>)
        })
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> super::BoxFuture<'a, Reopened> {
        self.0.reopen(identity)
    }

    fn survivors<'a>(
        &'a self,
        identity: &'a Identity,
    ) -> super::BoxFuture<'a, psys_session_journal::tools::Survivors> {
        self.0.survivors(identity)
    }

    fn check<'a>(
        &'a self,
        act: psys_session_journal::tools::Gone<'a>,
    ) -> super::BoxFuture<'a, Effect> {
        self.0.check(act)
    }
}

struct Worker {
    act: Act,
    identity: Option<Identity>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<(ActResult, super::outline::LeftOut)>,
}

/// Commands that lost their worker and may still run. A child shares the list
/// of its parent.
#[derive(Clone)]
pub(super) struct Left {
    tools: Arc<dyn Tools>,
    receipts: Arc<Mutex<Vec<Launched>>>,
}

impl Left {
    fn new(tools: Arc<dyn Tools>) -> Self {
        Self {
            tools,
            receipts: Arc::default(),
        }
    }

    fn receipts(&self) -> Vec<Launched> {
        self.receipts.lock().expect("commands left").clone()
    }

    fn push(&self, receipt: Launched) {
        self.receipts.lock().expect("commands left").push(receipt);
    }

    // These trees have lost their worker. Never signal a PID from a listing.
    // Ask the adapter about the original launch again on every attempt.
    async fn objection(&self) -> Option<String> {
        let receipts = self.receipts();
        let mut left = Vec::new();
        for receipt in &receipts {
            let Some(processes) = self.tools.survivors(&receipt.identity).await else {
                if stop_survivor(&*self.tools, &receipt.identity).await {
                    continue;
                }
                return Some(UNCONFIRMED.into());
            };
            for (pid, name) in processes {
                left.push(format!("{name} (PID {pid})"));
            }
        }
        if left.is_empty() {
            // Another session can have added one meanwhile.
            let mut now = self.receipts.lock().expect("commands left");
            now.retain(|receipt| !receipts.iter().any(|old| old.identity == receipt.identity));
            return None;
        }
        Some(format!(
            "Outward actions are blocked until the following processes exit: {}.",
            left.join(", ")
        ))
    }
}

pub(super) struct Workers {
    tools: Arc<dyn Tools>,
    queue: VecDeque<Worker>,
    stopped: Vec<(Option<Identity>, Act, ActResult)>,
    uncertain: Vec<Identity>,
    left: Left,
    /// What is left of the parent's commands holds back a child as well.
    above: Option<Left>,
    launches: LaunchIndex,
    /// Parts of the last result of each act that the model does not see.
    left_out: HashMap<u64, super::outline::LeftOut>,
}

impl Workers {
    pub(super) fn unconfirmed(&self) -> bool {
        !self.uncertain.is_empty() || !self.left.receipts().is_empty()
    }

    pub(super) fn new(tools: Arc<dyn Tools>, above: Option<Left>) -> Self {
        Self {
            left: Left::new(tools.clone()),
            above,
            tools,
            queue: VecDeque::new(),
            stopped: Vec::new(),
            uncertain: Vec::new(),
            launches: LaunchIndex::default(),
            left_out: HashMap::new(),
        }
    }

    pub(super) fn left_out(&self, act: Act) -> Option<&super::outline::LeftOut> {
        self.left_out.get(&act.id)
    }

    pub(super) fn left(&self) -> Left {
        self.left.clone()
    }

    pub(super) async fn objection(&self) -> Option<String> {
        match (self.left.objection().await, &self.above) {
            (None, Some(above)) => above.objection().await,
            (own, _) => own,
        }
    }

    pub(super) async fn launch<S: Store>(
        &mut self,
        session: &mut Session<S>,
        begun: Begun,
        health: &crate::RunHealth,
        stop: &psys_types::Cancel,
        preview: Option<super::progress::Preview>,
        question: Option<super::outline::Question>,
    ) -> Result<Option<(Launched, Box<dyn Running>)>, LaunchError> {
        let act = begun.call().act;
        let launch = session
            .launch_with_stop(&Gated(&*self.tools, health), begun, stop)
            .await;
        if let Err(LaunchError::Unknown(receipt)) = &launch {
            self.uncertain.push(receipt.identity.clone());
        }
        let (receipt, mut worker) = launch?;
        if worker.background() {
            return Ok(Some((receipt, worker)));
        }
        // Dropping the sender on a driver error also requests a stop. The
        // detached task still owns the handle and can finish the cleanup.
        let (stop, mut cancelled) = oneshot::channel();
        let printed = worker.output();
        let task = tokio::spawn(async move {
            let show = async {
                match (preview, printed) {
                    (Some(preview), Some(printed)) => preview.follow(printed).await,
                    _ => pending().await,
                }
            };
            let mut result = tokio::select! {
                biased;
                _ = &mut cancelled => {
                    let handed_over = worker.handed_over();
                    let stopped = worker.stop().await;
                    let result = if handed_over { ActResult::Unknown } else { stopped.into_result() };
                    return (result, Default::default());
                }
                result = worker.finish() => result,
                () = show => ActResult::Unknown,
            };
            let gaps = match question {
                // A stop never waits for advice about a finished result.
                Some(question) => tokio::select! {
                    biased;
                    _ = cancelled => Default::default(),
                    gaps = question.ask(&mut result) => gaps,
                },
                None => Default::default(),
            };
            (result, gaps)
        });
        self.queue.push_back(Worker {
            act,
            identity: Some(receipt.identity),
            stop: Some(stop),
            task,
        });
        Ok(None)
    }

    /// Answer a call that starts no worker, in its turn. A cut ends the wait.
    pub(super) fn enqueue(
        &mut self,
        act: Act,
        answer: impl Future<Output = ActResult> + Send + 'static,
    ) {
        let (stop, cancelled) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                result = answer => result,
                _ = cancelled => ActResult::Interrupted,
            };
            (result, Default::default())
        });
        self.queue.push_back(Worker {
            act,
            identity: None,
            stop: Some(stop),
            task,
        });
    }

    pub(super) async fn gone(&self, identity: &Identity) -> bool {
        stop_survivor(&*self.tools, identity).await
    }

    /// A background command ended without proof. Look for what is left of it,
    /// and hold back outward acts until it has gone. Returns whether it has.
    pub(super) async fn account(
        &mut self,
        session: &mut Session<super::Journal>,
        index: usize,
        receipt: &Launched,
    ) -> Result<bool, super::Error> {
        let gone = stop_survivor(&*self.tools, &receipt.identity).await;
        if !gone {
            self.watch(session, index, receipt.clone()).await?;
        }
        Ok(gone)
    }

    // Even a spawn failure waits behind previously dispatched siblings.
    pub(super) fn enqueue_failure(&mut self, act: Act, result: ActResult) {
        self.queue.push_back(Worker {
            act,
            identity: None,
            stop: None,
            task: tokio::spawn(async move { (result, Default::default()) }),
        });
    }

    pub(super) async fn finished(&mut self) -> (Act, ActResult) {
        let Some(first) = self.queue.front_mut() else {
            return pending().await;
        };
        // Every task runs independently. Borrow the head until ready so
        // losing a select branch never discards a result or changes order.
        let result = (&mut first.task).await;
        if matches!(
            &result,
            Ok((
                ActResult::Stopped { gone: false, .. } | ActResult::Unknown,
                _
            )) | Err(_)
        ) && let Some(identity) = &first.identity
        {
            self.uncertain.push(identity.clone());
        }
        let act = first.act;
        self.queue.pop_front();
        let (result, gaps) = result.unwrap_or((ActResult::Unknown, Default::default()));
        // Another run counts its acts from the start again.
        self.left_out.insert(act.id, gaps);
        (act, result)
    }

    pub(super) fn signal(&mut self) {
        // Signal the whole batch before waiting for any one tree to exit.
        for worker in &mut self.queue {
            worker.stop.take();
        }
    }
    pub(super) async fn cut(&mut self) -> bool {
        self.signal();
        while let Some(worker) = self.queue.front() {
            let identity = worker.identity.clone();
            let (act, result) = self.finished().await;
            self.stopped.push((identity, act, result));
        }
        self.confirm().await
    }

    pub(super) fn drain_stopped(&mut self) -> Vec<(Act, ActResult)> {
        self.stopped
            .drain(..)
            .map(|(_, act, result)| (act, result))
            .collect()
    }

    async fn watch(
        &mut self,
        session: &mut Session<super::Journal>,
        index: usize,
        receipt: Launched,
    ) -> Result<(), super::Error> {
        let marker = format!("survivor {index}");
        session.note(&marker).await?;
        self.left.push(receipt);
        Ok(())
    }

    pub(super) async fn guard_unconfirmed(
        &mut self,
        session: &mut Session<super::Journal>,
        acts: &[Act],
    ) -> Result<(), super::Error> {
        for (index, receipt) in self.launches.acts(session, acts)? {
            if let Some(i) = self.uncertain.iter().position(|id| *id == receipt.identity) {
                self.watch(session, index, receipt).await?;
                self.uncertain.swap_remove(i);
            }
        }
        Ok(())
    }

    pub(super) async fn reconcile<S: Store>(
        &mut self,
        session: &Session<S>,
        acts: &[Act],
    ) -> Result<bool, StoreError> {
        for (_, receipt) in self.launches.acts(session, acts)? {
            if !self.uncertain.contains(&receipt.identity) {
                self.uncertain.push(receipt.identity);
            }
        }
        Ok(self.confirm().await)
    }

    async fn confirm(&mut self) -> bool {
        for i in (0..self.uncertain.len()).rev() {
            let identity = &self.uncertain[i];
            let (gone, output) = stop_with_output(&*self.tools, identity).await;
            // The second handle can return more bytes for this same launch.
            // Join them across the handle boundary.
            if let Some((_, _, result)) = self
                .stopped
                .iter_mut()
                .find(|(id, _, _)| id.as_ref() == Some(identity))
            {
                match result {
                    ActResult::Stopped {
                        gone: confirmed,
                        text,
                    } => {
                        *confirmed = gone;
                        text.push_str(&output);
                    }
                    ActResult::Unknown if !output.is_empty() => {
                        *result = ActResult::Stopped { gone, text: output };
                    }
                    _ => {}
                }
            }
            if gone {
                self.uncertain.swap_remove(i);
            }
        }
        self.uncertain.is_empty()
    }

    // Called after reconcile succeeds. Only record can issue the Gone
    // capability, and it verifies absence again before asking about effects.
    pub(super) async fn check<S: Store>(
        &mut self,
        session: &mut Session<S>,
        act: Act,
    ) -> Result<Effect, StoreError> {
        let Some((index, _)) = self.launches.acts(session, &[act])?.pop() else {
            return Ok(Effect::DidNotHappen);
        };
        session.recover(&*self.tools, index).await
    }
}

const UNCONFIRMED: &str = "An earlier command could not be confirmed as ended.";

// A cut changes the reducer's marks before the worker exits. A result or a
// confirmed cut covers only launches preceding it, in that same run.
pub(super) async fn settle(
    session: &mut Session<super::Journal>,
    items: &[Item],
    mut workers: Option<&mut Workers>,
    interrupting: bool,
) -> Result<Vec<Launched>, super::Error> {
    let mut finished = HashMap::new();
    let mut gone = HashMap::new();
    for item in items {
        match &item.event {
            Entry::Loop(Event::Result { id }) => {
                finished.insert((item.run, *id), item.seq);
            }
            Entry::Loop(Event::Gone { sure: true, .. }) => {
                gone.insert(item.run, item.seq);
            }
            Entry::Ended { why, .. } if why != "StillRunning" => {
                gone.insert(item.run, item.seq);
            }
            _ => {}
        }
    }
    let mut reconciled = false;
    let mut left = Vec::new();
    // Without an adapter there is no index to keep, but an open launch in
    // the journal must still be found and refused below.
    let mut fresh = LaunchIndex::default();
    let launches = workers
        .as_deref_mut()
        .map_or(&mut fresh, |workers| &mut workers.launches);
    let (open, watched) = launches.unconfirmed(session)?;
    let background = launches.background.clone();
    for (index, receipt) in open {
        let after = |seq: &u64| *seq > index as u64;
        let tracked = watched.contains(&index);
        let beside = background.contains(&index);
        if !tracked
            && !beside
            && (gone.get(&receipt.run).is_some_and(after)
                || finished.get(&(receipt.run, receipt.act)).is_some_and(after))
        {
            continue;
        }
        let worker = workers
            .as_deref_mut()
            .ok_or(super::Error::Invalid("missing recovery adapter"))?;
        let tools = &*worker.tools;
        reconciled = true;
        if beside {
            // Its call was answered long ago, so nothing else will tell that
            // the command did not outlive the previous host.
            let (gone, text) = stop_with_output(tools, &receipt.identity).await;
            if !gone && !tracked {
                worker.watch(session, index, receipt.clone()).await?;
            } else if !gone {
                worker.left.push(receipt.clone());
            }
            let mark = super::tasks::end_mark(index, psys_types::How::Unknown, false, &text);
            session.note(&mark).await?;
            if !gone {
                left.push(receipt);
            }
            continue;
        }
        let interrupted = interrupting && receipt.run == session.run();
        if interrupted {
            let (gone, text) = stop_with_output(tools, &receipt.identity).await;
            save_output(session, receipt.act, &text).await?;
            if gone {
                continue;
            }
        }
        match tools.survivors(&receipt.identity).await {
            Some(processes) if processes.is_empty() => continue,
            // Interrupted workers already had a direct check above.
            None if !interrupted && stop_survivor(tools, &receipt.identity).await => continue,
            _ => {}
        }
        if !tracked {
            // A later Ended or parked record covers only the new workers.
            // Keep the original receipt index until the whole tree is gone.
            worker.watch(session, index, receipt.clone()).await?;
        } else {
            worker.left.push(receipt.clone());
        }
        left.push(receipt);
    }
    if reconciled && left.is_empty() {
        session.note("workers gone").await?;
    }
    Ok(left)
}

impl Drop for Workers {
    fn drop(&mut self) {
        // The queue's senders close automatically. A lost gate release
        // has no running handle, so clean it up by its durable identity.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            for identity in self.uncertain.drain(..) {
                let tools = self.tools.clone();
                runtime.spawn(async move { stop_survivor(&*tools, &identity).await });
            }
        }
    }
}

async fn stop_survivor(tools: &dyn Tools, identity: &Identity) -> bool {
    stop_with_output(tools, identity).await.0
}

async fn stop_with_output(tools: &dyn Tools, identity: &Identity) -> (bool, String) {
    match tools.reopen(identity).await {
        Reopened::Gone => (true, String::new()),
        Reopened::CannotTell => (false, String::new()),
        Reopened::Alive(worker) => {
            let stopped = worker.stop().await;
            (
                matches!(tools.reopen(identity).await, Reopened::Gone),
                stopped.text,
            )
        }
    }
}

pub(super) async fn save_output(
    session: &mut Session<super::Journal>,
    id: u64,
    text: &str,
) -> Result<(), StoreError> {
    if !text.is_empty() {
        session.note(&format!("cut-output {id} {text}")).await?;
    }
    Ok(())
}

pub(super) fn cut_output(session: &Session<super::Journal>, id: u64) -> Option<String> {
    let prefix = format!("cut-output {id} ");
    session.read().iter().rev().find_map(|line| {
        if !line.0.contains(&prefix) {
            return None;
        }
        let value: serde_json::Value = serde_json::from_str(&line.0).ok()?;
        if value["run"] != session.run().0 {
            return None;
        }
        Some(value["note"].as_str()?.strip_prefix(&prefix)?.to_owned())
    })
}

// Launches no mark has settled, and the journal indexes under a survivor mark.
type Open = (Vec<(usize, Launched)>, HashSet<usize>);

// Launch receipts and recovery marks read so far from one run's journal.
// An unfinished read can have several launches across openings.
#[derive(Clone, Default)]
struct LaunchIndex {
    // The driver reopens the session only to enter another run. Reopening can
    // drop a damaged tail, so nothing read before it may be reused.
    source: Option<(SessionKey, RunId)>,
    scanned: usize,
    // Every receipt stays here with its journal index. Effect checks still
    // need the original after a successful recovery settles it.
    all: Vec<(usize, Launched)>,
    // Positions in `all` that no later mark has settled.
    open: Vec<usize>,
    // Journal indexes of launches with a survivor mark.
    watched: HashSet<usize>,
    // Journal indexes of commands answered with a handle that have no end yet.
    background: HashSet<usize>,
    // An unreadable survivor mark damages recovery, but not a lookup by act.
    bad_mark: Option<u64>,
}

impl LaunchIndex {
    fn acts<S: Store>(
        &mut self,
        session: &Session<S>,
        acts: &[Act],
    ) -> Result<Vec<(usize, Launched)>, StoreError> {
        self.scan(session.key(), session.run(), session.read())?;
        Ok(self.matching(session.run(), acts))
    }

    fn unconfirmed<S: Store>(&mut self, session: &Session<S>) -> Result<Open, StoreError> {
        let scan = self.scan(session.key(), session.run(), session.read());
        self.recovery(scan)
    }

    fn matching(&self, run: RunId, acts: &[Act]) -> Vec<(usize, Launched)> {
        self.all
            .iter()
            .filter(|(_, receipt)| {
                receipt.run == run
                    && acts
                        .iter()
                        .any(|a| a.id == receipt.act && a.rev == receipt.revision)
            })
            .cloned()
            .collect()
    }

    fn recovery(&self, scan: Result<(), StoreError>) -> Result<Open, StoreError> {
        // A scan stops at damage, so a bad mark always precedes its error.
        if let Some(seq) = self.bad_mark {
            return Err(StoreError::Damaged { seq });
        }
        scan?;
        let open = self.open.iter().map(|at| self.all[*at].clone()).collect();
        Ok((open, self.watched.clone()))
    }

    // Validate session ownership before passing any recorded identity to the
    // adapter. Damage leaves `scanned` at its line, so every later query
    // reports the same line again.
    fn scan(&mut self, key: &SessionKey, run: RunId, lines: &[Json]) -> Result<(), StoreError> {
        if self.scanned > lines.len()
            || self
                .source
                .as_ref()
                .is_none_or(|(prior, id)| prior != key || *id != run)
        {
            *self = Self {
                source: Some((key.clone(), run)),
                ..Self::default()
            };
        }
        if self.scanned == lines.len() {
            return Ok(());
        }
        let owner = serde_json::json!({
            "product": key.owner.product(),
            "person": key.owner.person(),
            "agent": key.owner.agent(),
            "name": key.name,
        });
        for (index, line) in lines.iter().enumerate().skip(self.scanned) {
            self.read_line(&owner, index, line)?;
            self.scanned = index + 1;
        }
        Ok(())
    }

    fn read_line(
        &mut self,
        owner: &serde_json::Value,
        index: usize,
        line: &Json,
    ) -> Result<(), StoreError> {
        let seq = index as u64 + 1;
        let damaged = || StoreError::Damaged { seq };
        let mut entry: serde_json::Value = serde_json::from_str(&line.0).map_err(|_| damaged())?;
        if let Some(raw) = entry.get_mut("launched") {
            let receipt: Launched = serde_json::from_value(raw.take()).map_err(|_| damaged())?;
            if entry["session"] != *owner {
                return Err(damaged());
            }
            self.open.push(self.all.len());
            self.all.push((index, receipt));
            return Ok(());
        }
        if entry["session"] != *owner {
            return Ok(());
        }
        match entry["note"].as_str() {
            // A successful recovery settles all earlier receipts.
            Some("workers gone") => {
                self.open.clear();
                self.watched.clear();
                self.background.clear();
            }
            Some("parked") => {
                let Self {
                    all,
                    open,
                    watched,
                    background,
                    ..
                } = self;
                open.retain(|at| {
                    let (launch, receipt) = &all[*at];
                    watched.contains(launch)
                        || background.contains(launch)
                        || entry["run"] != receipt.run.0
                });
            }
            Some(note) => {
                if let Some(launch) = note.strip_prefix("background ") {
                    // Older hosts let anybody write a note.
                    if let Ok(launch) = launch.parse() {
                        self.background.insert(launch);
                    }
                } else if let Some(end) = note.strip_prefix("background-end ") {
                    let launch = end.split(' ').next().and_then(|n| n.parse().ok());
                    if let Some(launch) = launch.filter(|n| self.background.remove(n))
                        && !self.watched.contains(&launch)
                    {
                        self.open.retain(|at| self.all[*at].0 != launch);
                    }
                } else if let Some(launch) = note.strip_prefix("survivor ") {
                    match launch.parse() {
                        Ok(launch) => {
                            self.watched.insert(launch);
                        }
                        Err(_) => {
                            self.bad_mark.get_or_insert(seq);
                        }
                    }
                }
            }
            None => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
