// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Route Moirai actions through the same durable launch gate as worker tools.
use crate::{evidence, memory, seat::MemorySeat};
#[cfg(test)]
mod restart;
use psyche_outlets::{BoxFuture, past::Line};
use psyche_record::{
    Begun, Sessions,
    tools::{
        Effect, Gone, Identity, Launched, Pending, Release, Reopened, Running, Stopped, Tools,
    },
};
use psyche_types::{Act, ActResult, Call, Kind, Owner, RunId, SessionKey};
use std::{
    collections::BTreeSet,
    fs::File,
    io::Read,
    sync::{Arc, Mutex},
};

pub(crate) fn wrap(
    worker: Arc<dyn Tools>,
    sessions: Sessions,
    key: SessionKey,
    seat: Arc<dyn MemorySeat>,
    enabled: bool,
) -> Arc<dyn Tools> {
    Arc::new(MemoryTools {
        worker,
        sessions,
        key,
        seat,
        enabled,
    })
}

struct MemoryTools {
    worker: Arc<dyn Tools>,
    sessions: Sessions,
    key: SessionKey,
    seat: Arc<dyn MemorySeat>,
    enabled: bool,
}

fn is_memory(call: &Call) -> bool {
    matches!(call.tool.as_str(), "remember" | "correct")
}

impl MemoryTools {
    fn recorded(&self, run: RunId, act: &Act) -> Result<(Call, Line), &'static str> {
        let snapshot = self
            .sessions
            .entries(&self.key)
            .map_err(|_| "memory evidence not available")?;
        let (call, line) = evidence::resolve(
            &snapshot.items,
            &snapshot.utc_offsets,
            &snapshot.origins,
            &snapshot.withdrawn,
            &self.key,
            run,
            act,
        )?;
        if call.act != *act || !is_memory(&call) {
            return Err("expected a recorded memory action");
        }
        Ok((call, line))
    }
}

// PID zero cannot identify a worker. Never send it to process inspection.
// An old driver may still be draining its handles when a new adapter opens.
static ACTIVE: Mutex<BTreeSet<[u8; 16]>> = Mutex::new(BTreeSet::new());

struct Local([u8; 16]);

impl Local {
    fn reserve() -> Result<Self, String> {
        let mut id = [0; 16];
        File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut id))
            .map_err(|e| format!("cannot generate memory launch id: {e}"))?;
        if !ACTIVE
            .lock()
            .map_err(|_| "memory registry unavailable")?
            .insert(id)
        {
            return Err("duplicate memory launch id".into());
        }
        Ok(Self(id))
    }

    fn identity(&self) -> Identity {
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

impl Tools for MemoryTools {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        if !is_memory(begun.call()) {
            return self.worker.launch(begun);
        }
        Box::pin(async move {
            if !self.enabled {
                return Err("memory is disabled".into());
            }
            let act = begun.call().act;
            if begun.session() != &self.key || act.kind != Kind::Outward {
                return Err("invalid memory authorization".into());
            }
            let (call, line) = self.recorded(begun.run(), &act)?;
            if &call != begun.call() {
                return Err("memory call differs from authorization".into());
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
                    seat: self.seat.clone(),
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
        Box::pin(async move {
            if identity.start_time == 0
                && ACTIVE
                    .lock()
                    .is_ok_and(|ids| !ids.contains(&identity.launch_id))
            {
                Reopened::Gone
            } else {
                Reopened::CannotTell
            }
        })
    }

    fn survivors<'a>(
        &'a self,
        identity: &'a Identity,
    ) -> BoxFuture<'a, psyche_record::tools::Survivors> {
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
            memory::effect(self.seat.clone(), &self.key.owner, &call, &line).await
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
    seat: Arc<dyn MemorySeat>,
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
            match memory::save(save.seat, &save.owner, &save.call, &save.line).await {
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

#[cfg(test)]
mod tests {
    use super::*;
    use psyche_outlets::past::{By, What};
    use psyche_permission::{Decision, Gate, Rules};
    use psyche_record::{Session, tools::LaunchError};
    use psyche_types::{At, SourceRef};

    struct Worker(Arc<dyn MemorySeat>);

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
                        seat: self.0.clone(),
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
    async fn disabled_memory_refuses_both_actions_and_delegates_worker_calls() {
        let id = Local::reserve().unwrap();
        let dir = std::env::temp_dir().join(format!("memory-{:032x}", u128::from_be_bytes(id.0)));
        std::fs::create_dir(&dir).unwrap();
        let sessions = Sessions::at(&dir);
        let key = SessionKey {
            owner: Owner::new("app", "person", "agent").unwrap(),
            name: "session".into(),
        };
        let seat = Arc::new(crate::seat::open(dir.join("seat")).unwrap());
        let gate = Gate::new(Box::new(Worker(seat.clone())));
        let store = sessions.create(&key).unwrap();
        let mut session = Session::open(key.clone(), RunId(1), &gate, store)
            .await
            .unwrap();
        let tools = wrap(
            Arc::new(Worker(seat.clone())),
            sessions,
            key.clone(),
            seat,
            false,
        );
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
