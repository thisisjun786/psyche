// SPDX-License-Identifier: MIT
use psyche_outlets::store::StoreError;
use psyche_record::{
    Begun, Session, Store,
    tools::{Effect, Identity, LaunchError, Launched, Reopened, Tools},
};
use psyche_types::{Act, ActResult, Entry, Item, events::Event};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    future::pending,
    sync::Arc,
};
use tokio::{sync::oneshot, task::JoinHandle};

struct Worker {
    act: Act,
    identity: Option<Identity>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<ActResult>,
}

pub(super) struct Workers {
    tools: Arc<dyn Tools>,
    queue: VecDeque<Worker>,
    stopped: Vec<(Option<Identity>, Act, ActResult)>,
    uncertain: Vec<Identity>,
    descendants: Vec<Launched>,
}

impl Workers {
    pub(super) fn unconfirmed(&self) -> bool {
        !self.uncertain.is_empty() || !self.descendants.is_empty()
    }

    pub(super) fn new(tools: Arc<dyn Tools>) -> Self {
        Self {
            tools,
            queue: VecDeque::new(),
            stopped: Vec::new(),
            uncertain: Vec::new(),
            descendants: Vec::new(),
        }
    }

    // These trees have lost their worker. Never signal a PID from a listing.
    // Ask the adapter about the original launch again on every attempt.
    pub(super) async fn objection(&mut self) -> Option<String> {
        let mut left = Vec::new();
        for receipt in &self.descendants {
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
            self.descendants.clear();
            return None;
        }
        Some(format!(
            "Outward actions are blocked until the following processes exit: {}.",
            left.join(", ")
        ))
    }

    pub(super) async fn launch<S: Store>(
        &mut self,
        session: &mut Session<S>,
        begun: Begun,
    ) -> Result<(), LaunchError> {
        let act = begun.call().act;
        let launch = session.launch(&*self.tools, begun).await;
        if let Err(LaunchError::Unknown(receipt)) = &launch {
            self.uncertain.push(receipt.identity.clone());
        }
        let (receipt, mut worker) = launch?;
        // Dropping the sender on a driver error also requests a stop. The
        // detached task still owns the handle and can finish the cleanup.
        let (stop, cancelled) = oneshot::channel();
        let task = tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = cancelled => worker.stop().await.into_result(),
                result = worker.finish() => result,
            }
        });
        self.queue.push_back(Worker {
            act,
            identity: Some(receipt.identity),
            stop: Some(stop),
            task,
        });
        Ok(())
    }

    // Even a spawn failure waits behind previously dispatched siblings.
    pub(super) fn enqueue_failure(&mut self, act: Act, result: ActResult) {
        self.queue.push_back(Worker {
            act,
            identity: None,
            stop: None,
            task: tokio::spawn(async move { result }),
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
            Ok(ActResult::Stopped { gone: false, .. } | ActResult::Unknown) | Err(_)
        ) && let Some(identity) = &first.identity
        {
            self.uncertain.push(identity.clone());
        }
        let act = first.act;
        self.queue.pop_front();
        (act, result.unwrap_or(ActResult::Unknown))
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
        if session.stored_text(&marker) != marker {
            return Err(super::Error::Failure(UNCONFIRMED.into()));
        }
        session.note(&marker).await?;
        self.descendants.push(receipt);
        Ok(())
    }

    pub(super) async fn guard_unconfirmed(
        &mut self,
        session: &mut Session<super::Journal>,
        acts: &[Act],
    ) -> Result<(), super::Error> {
        for (index, receipt) in launches(session, Scope::Acts(acts))? {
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
        for (_, receipt) in launches(session, Scope::Acts(acts))? {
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
            // Join them before masking, including across the handle boundary.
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
        &self,
        session: &mut Session<S>,
        act: Act,
    ) -> Result<Effect, StoreError> {
        let Some((index, _)) = launches(session, Scope::Acts(&[act]))?.pop() else {
            return Ok(Effect::DidNotHappen);
        };
        session.recover(&*self.tools, index).await
    }
}

enum Scope<'a> {
    Acts(&'a [Act]),
    Unconfirmed(&'a mut HashSet<usize>),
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
    let mut watched = HashSet::new();
    let mut left = Vec::new();
    for (index, receipt) in launches(session, Scope::Unconfirmed(&mut watched))? {
        let after = |seq: &u64| *seq > index as u64;
        let tracked = watched.contains(&index);
        if !tracked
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
            worker.descendants.push(receipt.clone());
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
        let fragment = session.stored_fragment(text);
        session.note(&format!("cut-output {id} {fragment}")).await?;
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

// An unfinished read can have several launches across openings. Validate
// session ownership before passing any recorded identity to the adapter.
fn launches<S: Store>(
    session: &Session<S>,
    mut scope: Scope<'_>,
) -> Result<Vec<(usize, Launched)>, StoreError> {
    let key = session.key();
    let owner = serde_json::json!({
        "product": key.owner.product(),
        "person": key.owner.person(),
        "agent": key.owner.agent(),
        "name": key.name,
    });
    let mut found: Vec<(usize, Launched)> = Vec::new();
    for (index, line) in session.read().iter().enumerate() {
        let damaged = || StoreError::Damaged {
            seq: index as u64 + 1,
        };
        let mut entry: serde_json::Value = serde_json::from_str(&line.0).map_err(|_| damaged())?;
        // A successful recovery settles all earlier receipts. Keep them for
        // effect checks, which still need the original durable launch index.
        let Some(raw) = entry.get_mut("launched") else {
            if let Scope::Unconfirmed(watched) = &mut scope
                && entry["session"] == owner
            {
                match entry["note"].as_str() {
                    Some("workers gone") => {
                        found.clear();
                        watched.clear();
                    }
                    Some(note) if note.starts_with("survivor ") => {
                        watched.insert(note["survivor ".len()..].parse().map_err(|_| damaged())?);
                    }
                    Some("parked") => {
                        found.retain(|(i, r)| watched.contains(i) || entry["run"] != r.run.0)
                    }
                    _ => {}
                }
            }
            continue;
        };
        let receipt: Launched = serde_json::from_value(raw.take()).map_err(|_| damaged())?;
        if entry["session"] != owner {
            return Err(damaged());
        }
        if let Scope::Acts(acts) = scope
            && (receipt.run != session.run()
                || !acts
                    .iter()
                    .any(|a| a.id == receipt.act && a.rev == receipt.revision))
        {
            continue;
        }
        found.push((index, receipt));
    }
    Ok(found)
}
