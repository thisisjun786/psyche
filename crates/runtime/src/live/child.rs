// SPDX-License-Identifier: AGPL-3.0-only
//! One dedicated session. Only the parent holds the task and observes its end.
use super::{driver::Driver, *};
use crate::children::{Action, Children};
use psys_loop::{Event as Input, Why};
use psys_types::{ChildStarted, Entry, Item};
use std::time::Duration;
use tokio::task::JoinSet;

pub(super) struct Job {
    pub stop: Arc<StopSignal>,
    pub reopening: bool,
    pub ready: Option<oneshot::Sender<bool>>,
    pub act: Act,
    pub start: ChildStarted,
    pub opening: Opening,
    /// Set for a connection other than the parent's.
    pub(super) link: Option<super::Link>,
    /// Its instructions replace the parent's prefix.
    pub dedicated: bool,
    /// The call chose a kit or runs a program, so the product's worker kit does
    /// not apply.
    pub kit: bool,
    pub task: String,
    /// Set for a program, which then takes the place of the model.
    pub script: Option<Arc<str>>,
    /// What that program was made from.
    pub origin: store::Origin,
    /// See `Icarus::task_sources`.
    pub sources: Vec<Vec<psys_types::SourceRef>>,
    pub parent_filter: psys_session_journal::WithdrawalFilter,
    pub expires: u64,
    pub book: Children,
    pub feed: Feed,
}

pub(super) struct Completion {
    pub act: Act,
    pub start: ChildStarted,
    /// None means an earlier launch could not be confirmed gone on reopening.
    pub items: Result<Option<Vec<Item>>, Error>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Control {
    #[default]
    Run,
    Park,
    Stop,
}

struct Handle {
    session: String,
    stop: Arc<StopSignal>,
    alone: psys_types::Cancel,
    done: psys_types::Cancel,
}

#[derive(Default)]
pub(super) struct Group {
    pub(super) unconfirmed: Vec<Act>,
    tasks: JoinSet<Completion>,
    control: watch::Sender<Control>,
    pub(super) running: std::collections::HashSet<u64>,
    /// Each running child's session, tool signal and own request to stop.
    stops: std::collections::HashMap<u64, Handle>,
}

impl Group {
    pub fn launch(&mut self, app: Icarus, job: Job) {
        if self.running.insert(job.act.id) {
            let alone = psys_types::Cancel::default();
            let done = psys_types::Cancel::default();
            self.stops.insert(
                job.act.id,
                Handle {
                    session: job.start.child.name.clone(),
                    stop: job.stop.clone(),
                    alone: alone.clone(),
                    done: done.clone(),
                },
            );
            let work = execute(app, job, self.control.subscribe(), alone);
            self.tasks.spawn(async move {
                let completion = work.await;
                done.cancel();
                completion
            });
        }
    }

    /// The child ends through its own journal and is collected like any other.
    pub fn stop_one(&self, session: &str) -> bool {
        let Some(child) = self.stops.values().find(|child| child.session == session) else {
            return false;
        };
        child.alone.cancel();
        child.stop.cancel();
        true
    }

    /// Set once the child of this act has ended. None if it does not run here.
    pub fn done(&self, act: Act) -> Option<psys_types::Cancel> {
        self.stops.get(&act.id).map(|child| child.done.clone())
    }

    pub async fn next(&mut self) -> Result<Completion, Error> {
        if self.tasks.is_empty() {
            return std::future::pending().await;
        }
        let done = self
            .tasks
            .join_next()
            .await
            .expect("nonempty group")
            .map_err(|_| Error::Unavailable(Module::Icarus))?;
        self.running.remove(&done.act.id);
        self.stops.remove(&done.act.id);
        Ok(done)
    }

    pub fn signal(&self) {
        self.control.send_replace(Control::Stop);
    }

    pub async fn park(&mut self) -> Result<(), Error> {
        self.control.send_replace(Control::Park);
        let mut result = Ok(());
        while !self.tasks.is_empty() {
            if let Err(error) = self.next().await.and_then(|done| done.items) {
                result = Err(error);
            }
        }
        result
    }

    pub async fn stop(&mut self) -> Result<Vec<Completion>, Error> {
        self.signal();
        let mut completed = Vec::new();
        while !self.tasks.is_empty() {
            completed.push(self.next().await?);
        }
        self.control.send_replace(Control::Run);
        completed.sort_by_key(|c| c.act.id);
        Ok(completed)
    }
}

// Erase the recursive future type. Child and parent use the same driver.
fn execute(
    mut app: Icarus,
    mut job: Job,
    control: watch::Receiver<Control>,
    alone: psys_types::Cancel,
) -> BoxFuture<'static, Completion> {
    Box::pin(async move {
        let items = job.drive(&mut app, control, alone).await;
        Completion {
            act: job.act,
            start: job.start,
            items,
        }
    })
}

impl Job {
    async fn drive(
        &mut self,
        app: &mut Icarus,
        mut control: watch::Receiver<Control>,
        alone: psys_types::Cancel,
    ) -> Result<Option<Vec<Item>>, Error> {
        let key = &self.start.child;
        let grant = &self.start.grant;
        app.child = true;
        app.dedicated = self.dedicated;
        app.script = self.script.take();
        app.origin = std::mem::take(&mut self.origin);
        app.link = self.link.take();
        app.task_sources = std::mem::take(&mut self.sources);
        app.hands = if grant.tools.is_empty() {
            None
        } else {
            let program = app.parts.program_hands.as_ref();
            let bind = program
                .filter(|_| app.script.is_some())
                .or(app.parts.child_hands.as_ref())
                .ok_or(Error::Invalid("missing child tools"))?;
            Some(bind(key, grant)?)
        };
        let mut driver = Driver::open(
            app.clone(),
            key.clone(),
            self.opening.clone(),
            How::Either,
            Some((std::mem::take(&mut self.task), Delivery::Immediate)),
            self.feed.clone(),
            self.stop.clone(),
        )
        .await?;
        // Calls recorded before this opening were reported when they were made.
        driver.published = driver.opened;
        driver.publish()?;
        driver.session.guard_child(self.parent_filter.clone());
        driver.parent_filter = Some(self.parent_filter.clone());
        let items = driver.session.items()?.to_vec();
        // Opening has already checked the original launch. Do not run
        // the child again if that check left a worker outstanding.
        let unresolved = self.reopening
            && driver
                .workers
                .as_ref()
                .is_some_and(workers::Workers::unconfirmed);
        if let Some(ready) = self.ready.take() {
            let _ = ready.send(unresolved);
        }
        if unresolved {
            return Ok(None);
        }
        if !driver.active {
            return Ok(Some(items));
        }
        let action = self
            .book
            .revive(
                &self.start.call_id,
                key,
                &items,
                |_| Err(std::io::Error::other("missing child opening")),
                |_| Err(std::io::Error::other("premature child end")),
            )
            .map_err(|_| Error::Invalid("child does not match start"))?;
        let now = stream::now_ms();
        let remaining = self
            .expires
            .saturating_sub(now)
            .min(grant.limits.effective().ms);
        let initial = *control.borrow_and_update();
        // Only dedicated workers can reuse a different recorded prefix.
        // Older journals may contain the parent's private instructions or notes.
        let dedicated = driver
            .session
            .read()
            .first()
            .and_then(|line| serde_json::from_str::<serde_json::Value>(&line.0).ok())
            .is_some_and(|line| line["dedicated_worker"] == true);
        let inherited = items.iter().any(|item| match &item.event {
            Entry::Opened(o) => !o.tail.is_empty() || (o.fixed != self.opening.fixed && !dedicated),
            Entry::Note(name, _) => !dedicated && !guards::own(name),
            Entry::Shortened(s) => !dedicated && !s.notes.is_empty(),
            _ => false,
        });
        let incompatible = !self.kit
            && app
                .parts
                .worker
                .as_ref()
                .is_some_and(|worker| !worker.compatible(grant));
        if incompatible
            || inherited
            || matches!(action, Action::Stop(_))
            || initial == Control::Stop
            || remaining == 0
        {
            driver.queue.clear();
            driver.input(Input::Stop).await?;
        } else if initial == Control::Park {
            driver.command(Command::Close).await?;
            driver.publish()?;
            return Ok(Some(driver.session.items()?.to_vec()));
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let result = {
            let stop = driver.stop.clone();
            let run = driver.run(rx);
            tokio::pin!(run);
            tokio::select! {
                result = &mut run => result,
                command = async {
                    tokio::select! {
                        _ = control.changed() => *control.borrow(),
                        _ = alone.cancelled() => Control::Stop,
                        _ = tokio::time::sleep(Duration::from_millis(remaining)) => Control::Stop,
                    }
                } => {
                    let command = if command == Control::Stop {
                        stop.cancel();
                        Command::Stop(Default::default(), oneshot::channel().0)
                    } else {
                        Command::Close
                    };
                    let _ = tx.send((command, None));
                    run.await
                }
            }
        };
        if let Err(error) = result {
            driver.cut().await?;
            driver.publish()?;
            return Err(error);
        }
        driver.publish()?;
        Ok(Some(driver.session.items()?.to_vec()))
    }
}

pub(super) fn reason(why: Why) -> &'static str {
    match why {
        Why::Answer => "done",
        Why::Stopped | Why::CutOff => "cut",
        Why::Limit
        | Why::ModelFailed
        | Why::MalformedStream
        | Why::LocalPolicyBlock
        | Why::KeepsDying => "failed",
        Why::Open | Why::StillRunning => "unknown",
    }
}
