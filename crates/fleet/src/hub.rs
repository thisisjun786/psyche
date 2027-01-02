// SPDX-License-Identifier: AGPL-3.0-only
//! The one place that decides. It answers the owner and the workers, and it
//! never opens a connection to a worker.
use crate::{
    key::{Digest, Secret, Token, fresh_id},
    ledger::{BoxFuture, Change, Error, Ledger, Refusal},
    pass::Pass,
    records::*,
    spool::{Identity, Spool},
    worker::{Auth, Link, LinkError},
};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{Mutex, watch},
    time::{Instant, sleep, timeout_at},
};

/// The hub's own machine, which needs no invitation.
pub const LOCAL: &str = "local";
/// The longest that one poll is held open.
const WAIT: Duration = Duration::from_secs(20);
/// How soon a waiting worker sees what another process wrote to the ledger.
const LOOK: Duration = Duration::from_secs(1);

/// Unix milliseconds.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

fn computer_time() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as u64)
}

/// Where a host takes over receipts when it cannot share a transaction with
/// the ledger.
pub trait Inbox: Send + Sync {
    /// Record the receipt's ID together with whatever it changes in the host,
    /// in one transaction of the host. A known ID changes nothing and is a
    /// success. The hub sends a receipt again until this has succeeded.
    fn accept<'a>(&'a self, receipt: &'a Receipt) -> BoxFuture<'a, Result<(), Error>>;
}

pub struct Hub {
    ledger: Arc<dyn Ledger>,
    policy: Policy,
    clock: Clock,
    /// When a command last went through, unless a test lets time pass at once.
    heard: Option<Mutex<Option<u64>>>,
    changed: watch::Sender<()>,
}

impl Hub {
    #[must_use]
    pub fn new(ledger: Arc<dyn Ledger>, policy: Policy) -> Self {
        Self {
            ledger,
            policy,
            clock: Arc::new(computer_time),
            heard: Some(Mutex::default()),
            changed: watch::Sender::new(()),
        }
    }

    /// For tests that let time pass at once. That is no pause of the hub, unless
    /// the test asks for [`Self::noticing_pauses`].
    #[must_use]
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self.heard = None;
        self
    }

    /// Give every holder a full lease after the hub itself was away. It is so unless
    /// a test brought its own clock.
    #[must_use]
    pub fn noticing_pauses(mut self) -> Self {
        self.heard = Some(Mutex::default());
        self
    }

    #[must_use]
    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    #[must_use]
    pub fn now(&self) -> u64 {
        (self.clock)()
    }

    /// Run any command. The methods below name the usual ones.
    ///
    /// # Errors
    /// Fails if the rules refuse the command or the ledger is unavailable.
    pub async fn command(&self, command: Command) -> Result<Reply, Error> {
        let wakes = !matches!(
            command,
            Command::Poll { .. }
                | Command::Receipts { .. }
                | Command::Settle { .. }
                | Command::Nodes
                | Command::Jobs { .. }
                | Command::Job { .. }
        );
        let at = self.awake().await?;
        let applied = self.ledger.commit(self.change_at(at, command)).await?;
        if let Some(heard) = &self.heard {
            *heard.lock().await = Some(at);
        }
        if wakes || !applied.receipts.is_empty() {
            self.changed.send_replace(());
        }
        Ok(applied.reply)
    }

    fn change_at(&self, at: u64, command: Command) -> Change {
        Change {
            at,
            policy: self.policy.clone(),
            command,
        }
    }

    /// The time for the next command. [`Self::tend`] sends one every few seconds. If
    /// none went through for half a lease, the computer slept, the program stood
    /// still or the ledger was out of reach. No holder could be heard meanwhile, so
    /// their silence says nothing, and no command may see it before they get a full
    /// lease to report back.
    async fn awake(&self) -> Result<u64, Error> {
        let Some(heard) = &self.heard else {
            return Ok(self.now());
        };
        // Whoever comes second waits here until the leases are renewed.
        let mut heard = heard.lock().await;
        let now = self.now();
        // Several rounds of a hub that is there, whatever the policy.
        let away = (self.policy.lease / 2).max(4 * self.round());
        if heard.is_some_and(|last| now.saturating_sub(last) >= away) {
            self.ledger
                .commit(self.change_at(now, Command::Wake))
                .await?;
            *heard = Some(now);
        }
        Ok(now)
    }

    /// Milliseconds between two looks at silent holders.
    fn round(&self) -> u64 {
        let Policy { lease, grace, .. } = self.policy;
        (grace / 4).min(lease / 8).clamp(50, 5_000)
    }

    async fn job_of(&self, command: Command) -> Result<Job, Error> {
        match self.command(command).await? {
            Reply::Job(job) => Ok(*job),
            _ => Err(unexpected()),
        }
    }

    async fn node_of(&self, command: Command) -> Result<Node, Error> {
        match self.command(command).await? {
            Reply::Node(node) => Ok(*node),
            _ => Err(unexpected()),
        }
    }

    /// Permit one machine to join until `minutes` have passed.
    ///
    /// # Errors
    /// Fails if a name or label is invalid or the ledger is unavailable.
    pub async fn invite(
        &self,
        name: Option<String>,
        labels: Labels,
        minutes: u64,
    ) -> Result<Token, Error> {
        let token = Token {
            invite: fresh_id("invite")?,
            secret: Secret::fresh()?,
            pin: None,
        };
        let expires_at = self.now().saturating_add(minutes.saturating_mul(60_000));
        self.command(Command::Invite(Invite {
            id: token.invite.clone(),
            secret: token.secret.digest(),
            name,
            labels,
            expires_at,
            node: None,
        }))
        .await?;
        Ok(token)
    }

    /// Let the hub's own machine work too, with the key that its spool keeps.
    ///
    /// # Errors
    /// Fails if the owner removed it, or the spool or the ledger is unavailable.
    pub async fn join_here(&self, spool: &Spool) -> Result<Node, Error> {
        let known = self.nodes().await?.into_iter().find(|n| n.id == LOCAL);
        let who = match (spool.identity()?, known) {
            (Some(mut who), Some(known)) if who.node == LOCAL => {
                // A change of the key can have been cut off.
                if let Some(next) = who.next.take_if(|next| next.digest() == known.key) {
                    who.key = next;
                    spool.identify(&who)?;
                }
                who
            }
            // Also if the ledger was lost. A new one counts from 1 again, and
            // old reports must not pass for new ones.
            _ => {
                let who = Identity {
                    hub: LOCAL.into(),
                    node: LOCAL.into(),
                    key: Secret::fresh()?,
                    next: None,
                    pin: None,
                };
                spool.enter(&who)?;
                who
            }
        };
        self.node_of(Command::Local {
            id: LOCAL.into(),
            name: LOCAL.into(),
            key: who.key.digest(),
            facts: facts(),
        })
        .await
    }

    /// # Errors
    /// Fails if the node is unknown or removed, or the ledger is unavailable.
    pub async fn change(&self, node: &str, change: NodeChange) -> Result<Node, Error> {
        let node = node.into();
        self.node_of(Command::Change { node, change }).await
    }

    /// # Errors
    /// Fails if the ledger is unavailable.
    pub async fn nodes(&self) -> Result<Vec<Node>, Error> {
        match self.command(Command::Nodes).await? {
            Reply::Nodes(nodes) => Ok(nodes),
            _ => Err(unexpected()),
        }
    }

    /// # Errors
    /// Fails if the ID names other work, the named worker was removed or its
    /// version is untested, or the ledger is unavailable.
    pub async fn assign(&self, work: NewJob) -> Result<Job, Error> {
        self.job_of(Command::Assign(work)).await
    }

    /// Ask for a stop. The job shows as stopping until every run has ended.
    ///
    /// # Errors
    /// Fails if the job is unknown or the ledger is unavailable.
    pub async fn stop(&self, job: &str) -> Result<Job, Error> {
        self.job_of(Command::Stop { job: job.into() }).await
    }

    /// # Errors
    /// Fails if the job needs no decision or the ledger is unavailable.
    pub async fn decide(&self, job: &str, decision: Decision) -> Result<Job, Error> {
        let job = job.into();
        self.job_of(Command::Decide { job, decision }).await
    }

    /// Name another node for a job that nobody holds, or let any fitting one
    /// take it. A job whose node was removed shows as
    /// [`Shown::NeedsNode`](crate::records::Shown::NeedsNode) and waits for this. An
    /// earlier holder that comes back before anybody took over still goes on.
    ///
    /// # Errors
    /// Fails if somebody holds the job, it is stopping or settled, the node is
    /// unknown, removed or untested, or the ledger is unavailable.
    pub async fn reassign(&self, job: &str, node: Option<String>) -> Result<Job, Error> {
        let job = job.into();
        self.job_of(Command::Reassign { job, node }).await
    }

    /// # Errors
    /// Fails if the job is unknown or the ledger is unavailable.
    pub async fn job(&self, job: &str) -> Result<Job, Error> {
        self.job_of(Command::Job { job: job.into() }).await
    }

    /// # Errors
    /// Fails if the ledger is unavailable.
    pub async fn jobs(&self, all: bool) -> Result<Vec<Job>, Error> {
        match self.command(Command::Jobs { all }).await? {
            Reply::Jobs(jobs) => Ok(jobs),
            _ => Err(unexpected()),
        }
    }

    /// The job whose present run a [`crate::worker::Task::pass`] belongs to. Ask
    /// again for each use, because a pass ends with the run, a stop, a change of
    /// the worker's key or the removal of the worker.
    ///
    /// # Errors
    /// Refuses a pass that is wrong or has ended, or fails if the ledger is
    /// unavailable.
    pub async fn bearer(&self, pass: &str) -> Result<Job, Error> {
        let refused = || Error::Refused(Refusal::Key);
        let pass = Pass::parse(pass).ok_or_else(refused)?;
        let nodes = self.nodes().await?;
        let node = nodes.iter().find(|node| node.id == pass.node);
        node.filter(|node| node.revoked_at.is_none() && pass.fits(&node.key))
            .ok_or_else(refused)?;
        let job = self.job(&pass.job).await?;
        let run = job.runs.get(&pass.epoch);
        let present = job.epoch == pass.epoch
            && job.phase == Phase::Running
            && job.stop_at.is_none()
            && run.is_some_and(|run| run.node == pass.node && !run.ended);
        present.then_some(job).ok_or_else(refused)
    }

    /// Hand every waiting receipt to the host, oldest first. Returns how many
    /// it took.
    ///
    /// # Errors
    /// Stops at the first receipt that the host does not take. The next call
    /// starts there.
    pub async fn deliver(&self, inbox: &dyn Inbox) -> Result<usize, Error> {
        let mut taken = 0;
        loop {
            let Reply::Receipts(receipts) = self.command(Command::Receipts { limit: 64 }).await?
            else {
                return Err(unexpected());
            };
            if receipts.is_empty() {
                return Ok(taken);
            }
            for receipt in receipts {
                inbox.accept(&receipt).await?;
                let receipts = vec![receipt.id];
                self.command(Command::Settle { receipts }).await?;
                taken += 1;
            }
        }
    }

    /// Watch for changes that this hub made.
    #[must_use]
    pub fn changes(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    /// Call this once before the hub can be reached. Holders get a full lease
    /// to report back, since they may have worked on while the hub was away.
    ///
    /// # Errors
    /// Fails if the ledger is unavailable.
    pub async fn wake(&self) -> Result<(), Error> {
        self.command(Command::Wake).await.map(drop)
    }

    /// Take jobs from silent holders, forever.
    pub async fn tend(&self) {
        let pause = Duration::from_millis(self.round());
        loop {
            sleep(pause).await;
            // The store may be away for a moment. The next round tries again.
            let _ = self.command(Command::Sweep).await;
        }
    }

    // For workers.

    pub(crate) async fn enroll(&self, enroll: Enroll) -> Result<Node, Error> {
        let node = fresh_id("node")?;
        self.node_of(Command::Enroll { node, enroll }).await
    }

    pub(crate) async fn poll(&self, by: Proof, poll: Poll) -> Result<Orders, Error> {
        let mut changed = self.changed.subscribe();
        let deadline = Instant::now() + Duration::from_millis(poll.wait).min(WAIT);
        let mut first = true;
        loop {
            changed.borrow_and_update();
            let command = Command::Poll {
                by: by.clone(),
                poll: poll.clone(),
                first,
            };
            let Reply::Orders(orders) = self.command(command).await? else {
                return Err(unexpected());
            };
            if !orders.is_empty() || Instant::now() >= deadline {
                return Ok(orders);
            }
            first = false;
            // The hub owns the sender, so the wait ends by a change or by time.
            let _ = timeout_at(deadline.min(Instant::now() + LOOK), changed.changed()).await;
        }
    }
}

fn unexpected() -> Error {
    Error::Store("the ledger gave the wrong kind of answer".into())
}

/// What this machine says about itself when it joins.
#[must_use]
pub fn facts() -> Labels {
    [
        ("os", std::env::consts::OS),
        ("arch", std::env::consts::ARCH),
        ("version", env!("CARGO_PKG_VERSION")),
    ]
    .map(|(name, value)| (name.to_owned(), value.to_owned()))
    .into()
}

/// The hub in the same process, for its own machine.
impl Link for Hub {
    fn enroll(&self, enroll: Enroll) -> BoxFuture<'_, Result<String, LinkError>> {
        Box::pin(async move { Ok(Hub::enroll(self, enroll).await?.id) })
    }

    fn rotate(&self, auth: Auth, key: Digest) -> BoxFuture<'_, Result<(), LinkError>> {
        let by = auth.proof();
        Box::pin(async move {
            self.command(Command::Rotate { by, key }).await?;
            Ok(())
        })
    }

    fn poll(&self, auth: Auth, poll: Poll) -> BoxFuture<'_, Result<Orders, LinkError>> {
        Box::pin(async move { Ok(Hub::poll(self, auth.proof(), poll).await?) })
    }

    fn begin(
        &self,
        auth: Auth,
        job: String,
        epoch: u64,
        act: String,
        attempt: String,
    ) -> BoxFuture<'_, Result<(), LinkError>> {
        let by = auth.proof();
        Box::pin(async move {
            let command = Command::Begin {
                by,
                job,
                epoch,
                act,
                attempt,
            };
            self.command(command).await?;
            Ok(())
        })
    }

    fn report(
        &self,
        auth: Auth,
        reports: Vec<Report>,
    ) -> BoxFuture<'_, Result<Vec<Ack>, LinkError>> {
        let by = auth.proof();
        Box::pin(async move {
            match self.command(Command::Report { by, reports }).await? {
                Reply::Acks(acks) => Ok(acks),
                _ => Err(unexpected().into()),
            }
        })
    }
}

impl From<Error> for LinkError {
    fn from(error: Error) -> Self {
        match error {
            Error::Refused(refusal) => Self::Refused(refusal),
            Error::Store(cause) => Self::Away(cause),
        }
    }
}

impl From<Refusal> for LinkError {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}
