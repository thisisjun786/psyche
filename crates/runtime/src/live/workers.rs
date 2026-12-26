// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_outlets::store::StoreError;
use psyche_record::{
    Begun, Session, Store,
    tools::{Effect, Identity, LaunchError, Launched, Reopened, Tools},
};
use psyche_types::{Act, ActResult, Entry, Item, events::Event};
use std::{
    collections::{HashMap, VecDeque},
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
    stopped: Vec<(Act, ActResult)>,
    uncertain: Vec<Identity>,
}

impl Workers {
    pub(super) fn new(tools: Arc<dyn Tools>) -> Self {
        Self {
            tools,
            queue: VecDeque::new(),
            stopped: Vec::new(),
            uncertain: Vec::new(),
        }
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
        while !self.queue.is_empty() {
            let result = self.finished().await;
            self.stopped.push(result);
        }
        self.confirm().await
    }

    pub(super) fn drain_stopped(&mut self) -> Vec<(Act, ActResult)> {
        std::mem::take(&mut self.stopped)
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
            if stop_survivor(&*self.tools, &self.uncertain[i]).await {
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
    Unconfirmed,
}

// A cut changes the reducer's marks before the worker exits. A result or a
// confirmed cut covers only launches preceding it, in that same run.
pub(super) async fn settle(
    session: &mut Session<super::Journal>,
    items: &[Item],
    tools: Option<&dyn Tools>,
) -> Result<(), super::Error> {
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
    let mut sure = true;
    for (index, receipt) in launches(session, Scope::Unconfirmed)? {
        let after = |seq: &u64| *seq > index as u64;
        if gone.get(&receipt.run).is_some_and(after)
            || finished.get(&(receipt.run, receipt.act)).is_some_and(after)
        {
            continue;
        }
        let tools = tools.ok_or(super::Error::Invalid("missing recovery adapter"))?;
        sure &= stop_survivor(tools, &receipt.identity).await;
        reconciled = true;
    }
    if !sure {
        return Err(super::Error::Failure(
            "previous worker still running".into(),
        ));
    }
    if reconciled {
        session.note("workers gone").await?;
    }
    Ok(())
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
    match tools.reopen(identity).await {
        Reopened::Gone => true,
        Reopened::CannotTell => false,
        Reopened::Alive(worker) => {
            let _ = worker.stop().await;
            matches!(tools.reopen(identity).await, Reopened::Gone)
        }
    }
}

// An unfinished read can have several launches across openings. Validate
// session ownership before passing any recorded identity to the adapter.
fn launches<S: Store>(
    session: &Session<S>,
    scope: Scope<'_>,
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
            if matches!(scope, Scope::Unconfirmed) && entry["session"] == owner {
                match entry["note"].as_str() {
                    Some("workers gone") => found.clear(),
                    Some("parked") => found.retain(|(_, r)| entry["run"] != r.run.0),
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
