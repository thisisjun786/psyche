// SPDX-License-Identifier: AGPL-3.0-only
//! Trusted tool adapters own process handles. The journal alone authorizes
//! opening a gate or inspecting an effect after its worker tree has gone.

use super::{Begun, Refused, Session, Store, identity};
use psys_outlets::{BoxFuture, store::StoreError};
use psys_types::{ActResult, Cancel, Entry, RunId, SessionKey};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Identity {
    pub pid: u32,
    /// OS process start time in the adapter's stable native units.
    pub start_time: u64,
    /// Fresh random 128-bit value set in the worker environment before spawn.
    pub launch_id: [u8; 16],
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Launched {
    #[serde(with = "run_id")]
    pub run: RunId,
    pub act: u64,
    pub revision: u64,
    pub identity: Identity,
}

mod run_id {
    use psys_types::RunId;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(run: &RunId, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(run.0)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<RunId, D::Error> {
        u64::deserialize(input).map(RunId)
    }
}

#[derive(Debug)]
pub enum LaunchError {
    Refused(Refused),
    /// A current permission check failed before release. No worker could act.
    Revoked,
    /// No worker can act.
    Spawn(String),
    /// The receipt is durable but gate delivery is uncertain. Recover it.
    Unknown(Launched),
}

/// Single-use authority, never deserialized from the journal.
pub struct Release<'a>(&'a Launched);

impl Release<'_> {
    pub fn receipt(&self) -> &Launched {
        self.0
    }
}

/// Drop (including cancellation or host death) must close the gate without
/// acting. Only an explicit release matching this worker may open it.
pub trait Pending: Send {
    /// The exact frozen payload this worker will use. Required for actions
    /// in the person's name, including immutable attachment versions.
    fn final_call(&self) -> Option<&psys_types::Call> {
        None
    }

    fn identity(&self) -> Identity;
    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stopped {
    pub gone: bool,
    pub text: String,
}

impl Stopped {
    pub fn into_result(self) -> ActResult {
        ActResult::Stopped {
            gone: self.gone,
            text: self.text,
        }
    }
}

/// What a running call has printed so far. The adapter writes it while the
/// host reads it. Only the end is kept, so a flood never grows it.
#[derive(Clone, Debug)]
pub struct Output(Arc<Mutex<Printed>>);

#[derive(Debug)]
struct Printed {
    tail: VecDeque<u8>,
    total: u64,
    since: Instant,
}

impl Default for Output {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Printed {
            tail: VecDeque::new(),
            total: 0,
            since: Instant::now(),
        })))
    }
}

impl Output {
    /// The most bytes kept.
    pub const KEPT: usize = 64 * 1024;

    fn lock(&self) -> std::sync::MutexGuard<'_, Printed> {
        // Every update leaves the buffer whole, even after a panic elsewhere.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The command starts now. Time spent waiting for permission is not quiet.
    pub fn start(&self) {
        self.lock().since = Instant::now();
    }

    pub fn push(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let mut printed = self.lock();
        printed.total += bytes.len() as u64;
        printed.since = Instant::now();
        let new = &bytes[bytes.len().saturating_sub(Self::KEPT)..];
        let excess = (printed.tail.len() + new.len()).saturating_sub(Self::KEPT);
        printed.tail.drain(..excess);
        printed.tail.extend(new);
    }

    /// Every byte printed, including those no longer kept.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.lock().total
    }

    /// How long nothing has been printed.
    #[must_use]
    pub fn quiet(&self) -> Duration {
        self.lock().since.elapsed()
    }

    /// At most the last `limit` bytes as text. A character cut in half at
    /// either end is left out.
    #[must_use]
    pub fn text(&self, limit: usize) -> String {
        let (bytes, cut): (Vec<u8>, _) = {
            let printed = self.lock();
            let from = printed.tail.len().saturating_sub(limit);
            let kept = printed.tail.len() - from;
            let cut = kept as u64 != printed.total;
            (printed.tail.range(from..).copied().collect(), cut)
        };
        let start = if cut {
            let inside = |b: &&u8| **b & 0xc0 == 0x80;
            bytes.iter().take(3).take_while(inside).count()
        } else {
            0
        };
        let mut bytes = &bytes[start..];
        if let Err(error) = std::str::from_utf8(bytes)
            && error.error_len().is_none()
        {
            bytes = &bytes[..error.valid_up_to()];
        } else if let Some(at) = split_end(bytes) {
            bytes = &bytes[..at];
        }
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// Where a character starts that the last bytes do not finish.
fn split_end(bytes: &[u8]) -> Option<usize> {
    (1..=bytes.len().min(3)).find_map(|back| {
        let at = bytes.len() - back;
        let width = match bytes[at] {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => return None,
        };
        (width > back).then_some(at)
    })
}

pub trait Running: Send {
    /// What the call prints while it runs, if the adapter can tell.
    fn output(&self) -> Option<Output> {
        None
    }
    /// Whether the call asked to continue beside the conversation. The host
    /// then answers it at once with a handle.
    fn background(&self) -> bool {
        false
    }
    /// Cancellation must leave the handle usable for stop. Report Unknown
    /// when the result for the model could not be established.
    fn finish(&mut self) -> BoxFuture<'_, ActResult>;
    /// Whether something outside this worker may still carry out the act, such
    /// as a remote server that has the request. Asked just before stop, whose
    /// end then proves nothing about the act and is recorded as unknown.
    fn handed_over(&self) -> bool {
        false
    }
    /// End the entire tree. Return its output even if a survivor remains.
    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped>;
}

pub enum Reopened {
    Alive(Box<dyn Running>),
    Gone,
    CannotTell,
}

/// The tree for this exact recorded act has been confirmed gone.
pub struct Gone<'a> {
    session: &'a SessionKey,
    receipt: &'a Launched,
}

impl Gone<'_> {
    pub fn session(&self) -> &SessionKey {
        self.session
    }

    pub fn receipt(&self) -> &Launched {
        self.receipt
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Effect {
    Happened,
    DidNotHappen,
    Unknown,
}

pub type Survivors = Option<Vec<(u32, String)>>;

pub trait Tools: Send + Sync {
    /// Stable prerequisites from the host's plan, indexed by earlier act
    /// number in this run. An unclear dependency holds outward work only.
    fn prerequisites(&self, _begun: &Begun) -> Option<Vec<u64>> {
        Some(Vec::new())
    }

    /// Spawn behind a closed gate. Cancellation must also fail closed.
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>>;

    /// Verify all identity fields before returning a handle. Never signal
    /// a reused pid. Report CannotTell if the tree cannot be accounted for.
    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened>;

    /// Inspect the recorded launch without waiting for exit, taking the folder
    /// lock or ending anything. `Some(nonempty)` lists likely descendants
    /// by PID and executable basename. A marker alone is insufficient.
    /// `Some(empty)` confirms the tree is gone. `None` means unsupported
    /// or uncertain.
    fn survivors<'a>(&'a self, _identity: &'a Identity) -> BoxFuture<'a, Survivors> {
        Box::pin(async { None })
    }

    fn check<'a>(&'a self, act: Gone<'a>) -> BoxFuture<'a, Effect>;
}

impl<S: Store> Session<S> {
    /// The pending handle stays private across the sync. There is no await
    /// between successful append and delivery of the release capability.
    pub async fn launch(
        &mut self,
        tools: &dyn Tools,
        begun: Begun,
    ) -> Result<(Launched, Box<dyn Running>), LaunchError> {
        self.launch_with_stop(tools, begun, &Cancel::default())
            .await
    }

    /// A stop can cancel preparation, but never abandon a journal append.
    /// Check it again immediately before releasing the pending worker.
    pub async fn launch_with_stop(
        &mut self,
        tools: &dyn Tools,
        begun: Begun,
        stop: &Cancel,
    ) -> Result<(Launched, Box<dyn Running>), LaunchError> {
        if let Some(error) = &self.failed {
            return Err(LaunchError::Refused(Refused::Store(error.clone())));
        }
        if begun.allowed.gate() != self.gate.id() {
            return Err(LaunchError::Refused(Refused::OtherGate));
        }
        if begun.session() != self.key() {
            return Err(LaunchError::Refused(Refused::OtherSession));
        }
        if begun.run() != self.run() {
            return Err(LaunchError::Refused(Refused::OtherRun));
        }
        let run = begun.run();
        let act = begun.call().act;
        // The authenticated opening identifies the delegator.
        let child = match self.items.first().map(|item| &item.event) {
            Some(Entry::Opened(o)) => o.parent.as_ref(),
            _ => None,
        };
        let permitted = self
            .gate
            .recheck(&begun.allowed, child.map(|first| &first.parent));
        let ready = match tools.prerequisites(&begun) {
            Some(ids) => ids
                .into_iter()
                .all(|id| id < act.id && self.checked.succeeded(run, id)),
            None => act.kind == psys_types::Kind::Read,
        };
        if !ready
            || child.is_some_and(|first| !first.grant.tools.contains(&begun.call().tool))
            || !permitted(Some(begun.call()))
            || stop.is_cancelled()
        {
            return Err(LaunchError::Revoked);
        }
        let pending = {
            let mut preparing = tools.launch(begun);
            let mut cancelled = std::pin::pin!(stop.cancelled());
            std::future::poll_fn(|cx| {
                if cancelled.as_mut().poll(cx).is_ready() {
                    return std::task::Poll::Ready(Err(LaunchError::Revoked));
                }
                preparing.as_mut().poll(cx).map_err(LaunchError::Spawn)
            })
            .await?
        };
        // Never leave a launch receipt for a draft already known to be refused.
        if !permitted(pending.final_call()) || stop.is_cancelled() {
            return Err(LaunchError::Revoked);
        }
        let receipt = Launched {
            run,
            act: act.id,
            revision: act.rev,
            identity: pending.identity(),
        };
        let at = self
            .now()
            .map_err(|e| LaunchError::Refused(Refused::Store(e)))?;
        self.append(json!({"session": identity(self.key()), "launched": receipt,"at":at.0}))
            .await
            .map_err(|error| LaunchError::Refused(Refused::Store(error)))?;
        // Preparation and the durable write both yield. Dropping Pending
        // leaves the gate shut even if authority disappeared during either.
        if !permitted(pending.final_call()) || stop.is_cancelled() {
            return Err(LaunchError::Revoked);
        }
        match pending.release(Release(&receipt)) {
            Some(worker) => Ok((receipt, worker)),
            None => Err(LaunchError::Unknown(receipt)),
        }
    }

    /// Recover a launch by zero-based index in `read()`. An arbitrary
    /// caller-supplied identity cannot authorize a stop or an effect check.
    pub async fn recover(&mut self, tools: &dyn Tools, index: usize) -> Result<Effect, StoreError> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        #[derive(Deserialize)]
        struct Entry {
            session: serde_json::Value,
            launched: Launched,
        }
        let damaged = StoreError::Damaged {
            seq: (index as u64).saturating_add(1),
        };
        let entry: Entry = self
            .read()
            .get(index)
            .and_then(|line| serde_json::from_str(&line.0).ok())
            .filter(|entry: &Entry| {
                entry.session == identity(self.key()) && entry.launched.run == self.run()
            })
            .ok_or(damaged)?;
        let receipt = &entry.launched;
        match tools.reopen(&receipt.identity).await {
            Reopened::Alive(worker) => {
                // Even successful stop requires independent confirmation.
                let _ = worker.stop().await;
                if !matches!(tools.reopen(&receipt.identity).await, Reopened::Gone) {
                    return Ok(Effect::Unknown);
                }
            }
            Reopened::CannotTell => return Ok(Effect::Unknown),
            Reopened::Gone => {}
        }
        Ok(tools
            .check(Gone {
                session: self.key(),
                receipt,
            })
            .await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::store::{Opened, Writer};
    use psys_permission::{Decision, Gate, Rules};
    use psys_types::{Act, Call, Json, Kind, Owner};

    #[test]
    fn output_keeps_a_bounded_end_and_whole_characters() {
        let output = Output::default();
        output.push("한글".as_bytes());
        assert_eq!(output.text(usize::MAX), "한글");
        // Four bytes back is the middle of the first character.
        assert_eq!(output.text(4), "글");
        output.push(&"é".as_bytes()[..1]);
        assert_eq!(output.text(usize::MAX), "한글");
        output.push(&"é".as_bytes()[1..]);
        assert_eq!(output.text(usize::MAX), "한글é");
        output.push(&[0xff, b'a']);
        assert_eq!(output.text(2), "\u{fffd}a");
        output.push(&[0xff, 0xe2, 0x82]);
        assert!(output.text(usize::MAX).ends_with("a\u{fffd}"));

        for _ in 0..40 {
            output.push(&[b'x'; 5_000]);
        }
        output.push(&[b'y'; Output::KEPT * 2]);
        assert_eq!(output.text(usize::MAX), "y".repeat(Output::KEPT));
        assert_eq!(output.lock().tail.len(), Output::KEPT);
        assert!(output.total() > 300_000);
        output.push(b"");
        assert_eq!(output.text(3), "yyy");
    }

    const ID: Identity = Identity {
        pid: 42,
        start_time: 99,
        launch_id: [7; 16],
    };

    #[derive(Clone, Default)]
    struct Fake {
        log: Arc<Mutex<Vec<&'static str>>>,
        fail_sync: bool,
        confirm_stop: bool,
        personal: bool,
        withdraw_after_sync: bool,
        prepared: Option<Call>,
    }

    impl Fake {
        fn event(&self, name: &'static str) {
            self.log.lock().unwrap().push(name);
        }

        async fn begin(&self) -> (Session<Self>, Begun) {
            let gate = Gate::new(Box::new(self.clone()));
            let key = SessionKey {
                owner: Owner::new("app", "person", "agent").unwrap(),
                name: "session".into(),
            };
            let mut session = Session::open(key, RunId(7), &gate, self.clone())
                .await
                .unwrap();
            let call = Call {
                act: Act {
                    id: 13,
                    rev: 4,
                    kind: Kind::Outward,
                },
                tool: "fake".into(),
                args: "{}".into(),
            };
            let answer = self
                .personal
                .then(|| psys_permission::Answer::new(session.key(), session.run(), &call));
            let Decision::Allowed(token) =
                gate.decide(session.key(), session.run(), call, answer.as_ref())
            else {
                panic!("expected permission")
            };
            let begun = session.begin(vec![token]).await.unwrap().pop().unwrap();
            (session, begun)
        }
    }

    impl Rules for Fake {
        fn in_persons_name(&self, _: &SessionKey, _: &Call) -> bool {
            self.personal
        }

        fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
            Some(!self.withdraw_after_sync || !self.log.lock().unwrap().contains(&"synced"))
        }
    }

    impl Store for Fake {
        fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
            Box::pin(async move {
                Ok(Opened {
                    writer: Writer::issue(key, 1),
                    lines: vec![],
                    torn: false,
                })
            })
        }

        fn append<'a>(
            &'a self,
            _: &'a mut Writer,
            after: u64,
            lines: &'a [Json],
        ) -> BoxFuture<'a, Result<u64, StoreError>> {
            Box::pin(async move {
                assert_eq!(lines.len(), 1);
                if after == 0 {
                    self.event("allowed");
                } else {
                    let line: serde_json::Value = serde_json::from_str(&lines[0].0).unwrap();
                    assert!(line["at"].is_u64());
                    assert_eq!(
                        line["launched"],
                        json!({
                            "run": 7, "act": 13, "revision": 4,
                            "identity": {"pid": 42, "start_time": 99, "launch_id": vec![7u8; 16]}
                        })
                    );
                    if self.fail_sync {
                        self.event("failed");
                        return Err(StoreError::Unsure("sync failed".into()));
                    }
                    self.event("synced");
                }
                Ok(after + 1)
            })
        }
    }

    struct Waiting(Option<Fake>);

    impl Drop for Waiting {
        fn drop(&mut self) {
            if let Some(fake) = &self.0 {
                fake.event("closed");
            }
        }
    }

    impl Pending for Waiting {
        fn final_call(&self) -> Option<&Call> {
            self.0.as_ref()?.prepared.as_ref()
        }

        fn identity(&self) -> Identity {
            ID
        }

        fn release(mut self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
            assert_eq!(permit.receipt().identity, ID);
            let fake = self.0.take().unwrap();
            fake.event("released");
            Some(Box::new(fake))
        }
    }

    impl Running for Fake {
        fn finish(&mut self) -> BoxFuture<'_, ActResult> {
            Box::pin(async { ActResult::Unknown })
        }

        fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
            Box::pin(async move {
                self.event("stop");
                Stopped {
                    gone: true,
                    text: "partial".into(),
                }
            })
        }
    }

    impl Tools for Fake {
        fn launch(&self, _: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
            Box::pin(async move {
                self.event("pending");
                Ok(Box::new(Waiting(Some(self.clone()))) as Box<dyn Pending>)
            })
        }

        fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
            Box::pin(async move {
                assert_eq!(identity, &ID);
                self.event("reopen");
                if !self.log.lock().unwrap().contains(&"stop") {
                    Reopened::Alive(Box::new(self.clone()))
                } else if self.confirm_stop {
                    Reopened::Gone
                } else {
                    Reopened::CannotTell
                }
            })
        }

        fn check<'a>(&'a self, act: Gone<'a>) -> BoxFuture<'a, Effect> {
            Box::pin(async move {
                assert_eq!(act.session().name, "session");
                assert_eq!(
                    act.receipt(),
                    &Launched {
                        run: RunId(7),
                        act: 13,
                        revision: 4,
                        identity: ID
                    }
                );
                self.event("check");
                Effect::Happened
            })
        }
    }

    #[tokio::test]
    async fn a_missing_or_changed_personal_draft_cannot_be_released() {
        for altered in [false, true] {
            let mut fake = Fake {
                personal: true,
                ..Default::default()
            };
            let (mut session, begun) = fake.begin().await;
            if altered {
                fake.prepared = Some(Call {
                    args: r#"{"recipient":"another"}"#.into(),
                    ..begun.call().clone()
                });
            }
            assert!(matches!(
                session.launch(&fake, begun).await,
                Err(LaunchError::Revoked)
            ));
            assert_eq!(*fake.log.lock().unwrap(), ["allowed", "pending", "closed"]);
        }
    }

    #[tokio::test]
    async fn withdrawal_during_receipt_sync_keeps_the_gate_closed() {
        let fake = Fake {
            withdraw_after_sync: true,
            ..Default::default()
        };
        let (mut session, begun) = fake.begin().await;
        assert!(matches!(
            session.launch(&fake, begun).await,
            Err(LaunchError::Revoked)
        ));
        assert_eq!(
            *fake.log.lock().unwrap(),
            ["allowed", "pending", "synced", "closed"]
        );
    }

    #[tokio::test]
    async fn receipt_sync_precedes_release_and_recovery_requires_confirmation() {
        for confirm_stop in [true, false] {
            let fake = Fake {
                confirm_stop,
                ..Fake::default()
            };
            let (mut session, begun) = fake.begin().await;
            let (_, mut worker) = session.launch(&fake, begun).await.unwrap();
            assert_eq!(worker.finish().await, ActResult::Unknown);
            drop(worker);
            let effect = session.recover(&fake, 1).await.unwrap();
            let mut events = vec![
                "allowed", "pending", "synced", "released", "reopen", "stop", "reopen",
            ];
            if confirm_stop {
                assert_eq!(effect, Effect::Happened);
                events.push("check");
            } else {
                assert_eq!(effect, Effect::Unknown);
            }
            assert_eq!(*fake.log.lock().unwrap(), events);
        }
    }

    #[tokio::test]
    async fn another_run_cannot_launch_or_recover_the_worker() {
        let fake = Fake::default();
        let (mut session, begun) = fake.begin().await;
        session.run = RunId(8);
        assert!(matches!(
            session.launch(&fake, begun).await,
            Err(LaunchError::Refused(Refused::OtherRun))
        ));
        assert_eq!(*fake.log.lock().unwrap(), ["allowed"]);

        let (mut session, begun) = fake.begin().await;
        let (receipt, _worker) = session.launch(&fake, begun).await.unwrap();
        assert_eq!(receipt.run, RunId(7));
        session.run = RunId(8);
        assert!(matches!(
            session.recover(&fake, 1).await,
            Err(StoreError::Damaged { seq: 2 })
        ));
        assert!(!fake.log.lock().unwrap().contains(&"reopen"));
    }

    #[tokio::test]
    async fn failed_receipt_sync_drops_gate_without_release() {
        let fake = Fake {
            fail_sync: true,
            ..Fake::default()
        };
        let (mut session, begun) = fake.begin().await;
        assert!(matches!(
            session.launch(&fake, begun).await,
            Err(LaunchError::Refused(Refused::Store(StoreError::Unsure(_))))
        ));
        assert_eq!(session.read().len(), 1);
        assert_eq!(
            *fake.log.lock().unwrap(),
            ["allowed", "pending", "failed", "closed"]
        );
    }
}
