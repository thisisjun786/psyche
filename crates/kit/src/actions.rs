// SPDX-License-Identifier: AGPL-3.0-only
//! Route an engine's actions through the same durable launch gate as worker tools.
use crate::evidence;
use psys_outlets::{BoxFuture, past::Line};
use psys_session_journal::{
    Begun, Sessions,
    tools::{
        Effect, Gone, Identity, Launched, Pending, Release, Reopened, Running, Stopped, Survivors,
        Tools,
    },
};
use psys_types::{Act, ActResult, Call, Kind, Owner, RunId, SessionKey};
use std::{
    collections::BTreeSet,
    fs::File,
    io::Read,
    sync::{Arc, Mutex},
};

/// Acts of an engine that the person asked for, such as saving a memory. The
/// model proposes one like any other outward call and the same gate decides.
pub trait Actions: Send + Sync {
    /// Whether this tool belongs to the engine. Every other one goes to the worker.
    fn owns(&self, tool: &str) -> bool;

    /// Why no action can run now, if so.
    fn refusal(&self) -> Option<&'static str> {
        None
    }

    /// Commit the call. `line` is the recorded message that holds its quote.
    /// Dropping the future must leave nothing running.
    fn save<'a>(
        &'a self,
        owner: &'a Owner,
        call: &'a Call,
        line: &'a Line,
    ) -> BoxFuture<'a, Result<(), String>>;

    /// Whether the same call reached the store before the process ended.
    fn effect<'a>(
        &'a self,
        owner: &'a Owner,
        call: &'a Call,
        line: &'a Line,
    ) -> BoxFuture<'a, Effect>;
}

pub fn wrap(
    worker: Arc<dyn Tools>,
    sessions: Sessions,
    key: SessionKey,
    actions: Arc<dyn Actions>,
) -> Arc<dyn Tools> {
    Arc::new(EngineTools {
        worker,
        sessions,
        key,
        actions,
    })
}

struct EngineTools {
    worker: Arc<dyn Tools>,
    sessions: Sessions,
    key: SessionKey,
    actions: Arc<dyn Actions>,
}

impl EngineTools {
    fn recorded(&self, run: RunId, act: &Act) -> Result<(Call, Line), &'static str> {
        let snapshot = self
            .sessions
            .entries(&self.key)
            .map_err(|_| "action evidence not available")?;
        let (call, line) = evidence::resolve(
            &snapshot.items,
            &snapshot.utc_offsets,
            &snapshot.origins,
            &snapshot.withdrawn,
            &self.key,
            run,
            act,
        )?;
        if call.act != *act || !self.actions.owns(&call.tool) {
            return Err("expected a recorded action");
        }
        Ok((call, line))
    }
}

// PID zero cannot identify a worker. Never send it to process inspection.
// An old driver may still be draining its handles when a new adapter opens.
static ACTIVE: Mutex<BTreeSet<[u8; 16]>> = Mutex::new(BTreeSet::new());

pub(crate) struct Local([u8; 16]);

impl Local {
    pub(crate) fn reserve() -> Result<Self, String> {
        let mut id = [0; 16];
        File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut id))
            .map_err(|e| format!("cannot generate launch id: {e}"))?;
        if !ACTIVE
            .lock()
            .map_err(|_| "launch registry unavailable")?
            .insert(id)
        {
            return Err("duplicate launch id".into());
        }
        Ok(Self(id))
    }

    pub(crate) fn identity(&self) -> Identity {
        Identity {
            pid: 0,
            start_time: 0,
            launch_id: self.0,
        }
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        if let Ok(mut active) = ACTIVE.lock() {
            active.remove(&self.0);
        }
    }
}

/// Whether a launch without a process has ended.
pub(crate) fn gone(identity: &Identity) -> Reopened {
    if identity.start_time == 0
        && ACTIVE
            .lock()
            .is_ok_and(|ids| !ids.contains(&identity.launch_id))
    {
        Reopened::Gone
    } else {
        Reopened::CannotTell
    }
}

impl Tools for EngineTools {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        if !self.actions.owns(&begun.call().tool) {
            return self.worker.launch(begun);
        }
        Box::pin(async move {
            if let Some(why) = self.actions.refusal() {
                return Err(why.into());
            }
            let act = begun.call().act;
            if begun.session() != &self.key || act.kind != Kind::Outward {
                return Err("invalid action authorization".into());
            }
            let (call, line) = self.recorded(begun.run(), &act)?;
            if &call != begun.call() {
                return Err("call differs from authorization".into());
            }
            let local = Local::reserve()?;
            Ok(Box::new(Waiting {
                expected: Launched {
                    run: begun.run(),
                    act: act.id,
                    revision: act.rev,
                    identity: local.identity(),
                },
                local,
                save: Save {
                    actions: self.actions.clone(),
                    owner: self.key.owner.clone(),
                    call,
                    line,
                },
            }) as Box<dyn Pending>)
        })
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        if identity.pid != 0 {
            return self.worker.reopen(identity);
        }
        Box::pin(async move { gone(identity) })
    }

    fn survivors<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Survivors> {
        if identity.pid != 0 {
            return self.worker.survivors(identity);
        }
        Box::pin(
            async move { matches!(self.reopen(identity).await, Reopened::Gone).then(Vec::new) },
        )
    }

    fn check<'a>(&'a self, gone: Gone<'a>) -> BoxFuture<'a, Effect> {
        if gone.receipt().identity.pid != 0 {
            return self.worker.check(gone);
        }
        Box::pin(async move {
            if gone.session() != &self.key {
                return Effect::Unknown;
            }
            let receipt = gone.receipt();
            let act = Act {
                id: receipt.act,
                rev: receipt.revision,
                kind: Kind::Outward,
            };
            let Ok((call, line)) = self.recorded(receipt.run, &act) else {
                return Effect::Unknown;
            };
            self.actions.effect(&self.key.owner, &call, &line).await
        })
    }
}

struct Waiting {
    expected: Launched,
    local: Local,
    save: Save,
}

impl Pending for Waiting {
    fn identity(&self) -> Identity {
        self.expected.identity.clone()
    }

    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        if permit.receipt() != &self.expected {
            return None;
        }
        Some(Box::new(Released(Some((self.local, self.save)))))
    }
}

struct Save {
    actions: Arc<dyn Actions>,
    owner: Owner,
    call: Call,
    line: Line,
}

struct Released(Option<(Local, Save)>);

impl Running for Released {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(async move {
            // The future owns the entire action. Cancellation drops it without
            // leaving a detached writer or allowing another finish to replay it.
            let Some((_local, save)) = self.0.take() else {
                return ActResult::Unknown;
            };
            match save.actions.save(&save.owner, &save.call, &save.line).await {
                Ok(()) => ActResult::Completed("saved".into()),
                Err(error) => ActResult::Failed(error),
            }
        })
    }

    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        drop(self);
        Box::pin(async {
            Stopped {
                gone: true,
                text: String::new(),
            }
        })
    }
}

/// Serve one tool that this process answers at once from its own memory. It
/// starts no worker and changes nothing, so it may run again after a crash.
pub(crate) fn answered(
    tools: Arc<dyn Tools>,
    name: &'static str,
    answer: impl Fn(&Call) -> ActResult + Send + Sync + 'static,
) -> Arc<dyn Tools> {
    answered_in(tools, name, move |_, call| answer(call))
}

/// The same for an answer that depends on the session that runs the call.
pub(crate) fn answered_in(
    tools: Arc<dyn Tools>,
    name: &'static str,
    answer: impl Fn(&SessionKey, &Call) -> ActResult + Send + Sync + 'static,
) -> Arc<dyn Tools> {
    answered_later_in(tools, name, move |session, call| {
        let result = answer(session, call);
        Box::pin(async move { result })
    })
}

/// The same for an answer that waits a moment, such as for engine storage.
pub fn answered_later(
    tools: Arc<dyn Tools>,
    name: &'static str,
    answer: impl Fn(&Call) -> BoxFuture<'static, ActResult> + Send + Sync + 'static,
) -> Arc<dyn Tools> {
    answered_later_in(tools, name, move |_, call| answer(call))
}

/// The same for an answer that also depends on the session.
pub(crate) fn answered_later_in(
    tools: Arc<dyn Tools>,
    name: &'static str,
    answer: impl Fn(&SessionKey, &Call) -> BoxFuture<'static, ActResult> + Send + Sync + 'static,
) -> Arc<dyn Tools> {
    Arc::new(AnsweredTools {
        tools,
        name,
        answer: Box::new(answer),
    })
}

type Answer = dyn Fn(&SessionKey, &Call) -> BoxFuture<'static, ActResult> + Send + Sync;

struct AnsweredTools {
    tools: Arc<dyn Tools>,
    name: &'static str,
    answer: Box<Answer>,
}

impl Tools for AnsweredTools {
    fn prerequisites(&self, begun: &Begun) -> Option<Vec<u64>> {
        if begun.call().tool == self.name {
            return Some(Vec::new());
        }
        self.tools.prerequisites(begun)
    }

    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        if begun.call().tool != self.name {
            return self.tools.launch(begun);
        }
        let answer = (self.answer)(begun.session(), begun.call());
        Box::pin(async move {
            let result = answer.await;
            let local = Local::reserve()?;
            let act = begun.call().act;
            Ok(Box::new(Ready {
                expected: Launched {
                    run: begun.run(),
                    act: act.id,
                    revision: act.rev,
                    identity: local.identity(),
                },
                _local: local,
                result,
            }) as Box<dyn Pending>)
        })
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        if identity.pid != 0 {
            return self.tools.reopen(identity);
        }
        Box::pin(async move { gone(identity) })
    }

    fn survivors<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Survivors> {
        if identity.pid != 0 {
            return self.tools.survivors(identity);
        }
        Box::pin(async move { matches!(gone(identity), Reopened::Gone).then(Vec::new) })
    }

    fn check<'a>(&'a self, act: Gone<'a>) -> BoxFuture<'a, Effect> {
        self.tools.check(act)
    }
}

struct Ready {
    expected: Launched,
    _local: Local,
    result: ActResult,
}

impl Pending for Ready {
    fn identity(&self) -> Identity {
        self.expected.identity.clone()
    }

    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        if permit.receipt() != &self.expected {
            return None;
        }
        Some(self)
    }
}

impl Running for Ready {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        let result = self.result.clone();
        Box::pin(async move { result })
    }

    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        Box::pin(async {
            Stopped {
                gone: true,
                text: String::new(),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::past::{By, What};
    use psys_permission::{Decision, Gate, Rules};
    use psys_session_journal::{Session, tools::LaunchError};
    use psys_types::{At, SourceRef};

    struct Closed;

    impl Actions for Closed {
        fn owns(&self, tool: &str) -> bool {
            matches!(tool, "remember" | "correct")
        }
        fn refusal(&self) -> Option<&'static str> {
            Some("memory is disabled")
        }
        fn save<'a>(
            &'a self,
            _: &'a Owner,
            _: &'a Call,
            _: &'a Line,
        ) -> BoxFuture<'a, Result<(), String>> {
            panic!("no action may run")
        }
        fn effect<'a>(&'a self, _: &'a Owner, _: &'a Call, _: &'a Line) -> BoxFuture<'a, Effect> {
            panic!("no action was recorded")
        }
    }

    struct Worker;

    impl Rules for Worker {
        fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
            Some(true)
        }
    }

    impl Tools for Worker {
        fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
            // Exercise the real release gate with synthetic receipts. No
            // fixture action should run, even when the receipt matches.
            Box::pin(async move {
                let local = Local::reserve()?;
                let call = begun.call();
                let mut identity = local.identity();
                match call.tool.as_str() {
                    "shell" => identity.pid = 42,
                    "local" | "mismatch" => {}
                    _ => panic!("memory action reached worker"),
                }
                Ok(Box::new(Waiting {
                    expected: Launched {
                        run: begun.run(),
                        act: call.act.id,
                        revision: call.act.rev + u64::from(call.tool == "mismatch"),
                        identity,
                    },
                    local,
                    save: Save {
                        actions: Arc::new(Closed),
                        owner: begun.session().owner.clone(),
                        call: call.clone(),
                        line: Line {
                            utc_offset_min: None,
                            of: None,
                            source: SourceRef {
                                id: "test".into(),
                                revision: 1,
                            },
                            at: At(1),
                            what: What::Said {
                                by: By::Person,
                                text: "test".into(),
                            },
                        },
                    },
                }) as Box<dyn Pending>)
            })
        }

        fn reopen<'a>(&'a self, id: &'a Identity) -> BoxFuture<'a, Reopened> {
            assert_eq!(id.pid, 42);
            Box::pin(async { Reopened::Gone })
        }

        fn check<'a>(&'a self, gone: Gone<'a>) -> BoxFuture<'a, Effect> {
            assert_eq!(gone.receipt().identity.pid, 42);
            Box::pin(async { Effect::Happened })
        }
    }

    #[tokio::test]
    async fn a_closed_engine_refuses_its_actions_and_delegates_worker_calls() {
        let id = Local::reserve().unwrap();
        let dir = std::env::temp_dir().join(format!("memory-{:032x}", u128::from_be_bytes(id.0)));
        std::fs::create_dir(&dir).unwrap();
        let sessions = Sessions::at(&dir);
        let key = SessionKey {
            owner: Owner::new("app", "person", "agent").unwrap(),
            name: "session".into(),
        };
        let gate = Gate::new(Box::new(Worker));
        let store = sessions.create(&key).unwrap();
        let mut session = Session::open(key.clone(), RunId(1), &gate, store)
            .await
            .unwrap();
        let tools = wrap(Arc::new(Worker), sessions, key.clone(), Arc::new(Closed));
        let names = ["remember", "correct", "shell", "local", "mismatch"];
        for (index, name) in names.into_iter().enumerate() {
            let call = Call {
                act: Act {
                    id: index as u64,
                    rev: 1,
                    kind: Kind::Outward,
                },
                tool: name.into(),
                args: "{}".into(),
            };
            let Decision::Allowed(token) = gate.decide(&key, session.run(), call, None) else {
                panic!("test gate refused call");
            };
            let begun = session.begin(vec![token]).await.unwrap().pop().unwrap();
            let receipt_index = session.read().len();
            let launch = session.launch(&*tools, begun).await;
            match name {
                "remember" | "correct" => assert!(matches!(
                    launch,
                    Err(LaunchError::Spawn(msg)) if msg == "memory is disabled"
                )),
                "mismatch" => assert!(matches!(launch, Err(LaunchError::Unknown(_)))),
                _ => {
                    let (receipt, handle) = launch.unwrap();
                    if name == "local" {
                        assert!(matches!(
                            tools.reopen(&receipt.identity).await,
                            Reopened::CannotTell
                        ));
                    }
                    assert!(handle.stop().await.gone);
                    assert!(matches!(
                        tools.reopen(&receipt.identity).await,
                        Reopened::Gone
                    ));
                    let effect = session.recover(&*tools, receipt_index).await.unwrap();
                    // A local receipt without recorded evidence is uncertain.
                    assert_eq!(
                        effect,
                        if name == "shell" {
                            Effect::Happened
                        } else {
                            Effect::Unknown
                        }
                    );
                }
            }
        }
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
