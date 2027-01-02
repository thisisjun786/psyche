// SPDX-License-Identifier: AGPL-3.0-only
mod common;

use psys_outlets::{At, BoxFuture, Cancel, Json, Owner, commit::*, model::*, run::*};
use psys_runtime::{
    drive::{Driver, Outcome, Runner, seat::FileSeat},
    host::private::PrivateHost,
};
use std::sync::Arc;

struct Queue(Arc<FileSeat>, bool);

impl Worker for Queue {
    fn name(&self) -> &str {
        "queue"
    }
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        _: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            let done = self.0.done(self.name(), owner, 0, 9).await.unwrap();
            let Some(&key) = [
                "first", "next", "third", "fourth", "fifth", "sixth", "seventh",
            ]
            .get(done.len()) else {
                return Ok(None);
            };
            let step = Step {
                owner: owner.clone(),
                engine: self.name().into(),
                key: StepKey(key.into()),
                basis: vec![],
                seen: Some(done.last().map_or(0, |row| row.0)),
            };
            let run = Private {
                attempt_ms: None,
                call: None,
                thinking: None,
                max_output: None,
                owner: owner.clone(),
                label: "proof".into(),
                lane: Lane("proof".into()),
                model: "script".into(),
                effort: "low".into(),
                instructions: "Return a number".into(),
                input: key.into(),
                looks: vec![],
                files: vec![],
                shape: Shape {
                    name: "integer".into(),
                    schema: Json(r#"{"type":"integer"}"#.into()),
                    tries: 1,
                },
                urgency: Urgency::Work,
                limits: Limits {
                    turns: 1,
                    retries: 0,
                    deaths: 0,
                    all_deaths: 0,
                    ms: 10,
                },
            };
            Ok(Some(Todo::Ask(step, Runs::one(run))))
        })
    }
    fn read(&self, step: &Step, asked: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        assert_eq!(asked[0].run.input, step.key.0);
        if self.1 {
            return Err(WorkerError("valid shape but no matching quote".into()));
        }
        Ok(vec![Proposal {
            kind: "answer".into(),
            body: asked[0].answer.clone(),
            at: At(0),
            made_from: vec![],
        }])
    }
    fn give_up(&self, _: &Step) -> Vec<Proposal> {
        vec![Proposal {
            kind: "gave-up".into(),
            at: At(0),
            body: Json("null".into()),
            made_from: vec![],
        }]
    }
    fn shorter(&self, _: &Step, _: &Private) -> Option<Private> {
        None
    }
}

#[derive(Clone, Copy)]
enum Provider {
    Refuse,
    Timeout,
    AlwaysRefuse,
    Offline,
    Healthy,
}
struct Response(std::vec::IntoIter<Piece>, bool);
impl Answering for Response {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async {
            match self.0.next() {
                Some(piece) => Some(Ok(piece)),
                None if self.1 => std::future::pending().await,
                None => None,
            }
        })
    }
}
impl Model for Provider {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let pieces = match self {
                Self::Offline => return Err(ModelError::Later { after_ms: None }),
                Self::Refuse if common::input(wire) == "first" => vec![Piece::End(Stop::Refused)],
                Self::Timeout if common::input(wire) == "first" => vec![Piece::Text("7".into())],
                Self::AlwaysRefuse => return Err(ModelError::Refused("invalid request".into())),
                Self::Healthy | Self::Refuse | Self::Timeout => {
                    vec![Piece::Text("7".into()), Piece::End(Stop::Done)]
                }
            };
            Ok(
                Box::new(Response(pieces.into_iter(), matches!(self, Self::Timeout)))
                    as Box<dyn Answering>,
            )
        })
    }
}

async fn exercise(failure: Provider, wakes: u64) -> Vec<(String, String)> {
    let dir = tempfile::tempdir().unwrap();
    let queue = Queue(
        Arc::new(FileSeat::open(dir.path().join("state")).unwrap()),
        false,
    );
    queue.0.start(queue.name()).await.unwrap();
    let owner = Owner::new("app", "reader", "agent").unwrap();
    for n in 0..wakes + 2 {
        let provider = if n >= wakes && matches!(failure, Provider::Offline) {
            Provider::Healthy
        } else {
            failure
        };
        let host = PrivateHost::new(Arc::new(provider), 64);
        let driver = Driver {
            host: Runner::Private(&host),
            seat: queue.0.clone(),
            owner: &owner,
            hold_ms: 20,
            max_tries: 2,
        };
        driver.work(&queue, At(20 * n), &Cancel::default()).await;
    }
    queue
        .0
        .read(queue.name(), &owner, 0, 5)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.key.0, r.proposal.kind))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_permanently_refused_step_cannot_starve_the_next() {
    for failure in [Provider::Refuse, Provider::Timeout] {
        assert_eq!(
            exercise(failure, 2).await,
            [
                ("first".into(), "gave-up".into()),
                ("next".into(), "answer".into())
            ]
        );
    }
}

#[tokio::test(start_paused = true)]
async fn prolonged_outage_never_spends_the_sources_attempts() {
    assert_eq!(
        exercise(Provider::Offline, 64).await,
        [
            ("first".into(), "answer".into()),
            ("next".into(), "answer".into())
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn three_distinct_give_ups_stop_across_reopens_and_answer_resets_count() {
    for (reset, rejected) in [(false, false), (true, false), (false, true)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state");
        let owner = Owner::new("app", "reader", "agent").unwrap();
        FileSeat::open(&path).unwrap().start("queue").await.unwrap();
        let third = if reset { 11 } else { 6 };
        for n in 1..=third + 1 {
            let queue = Queue(Arc::new(FileSeat::open(&path).unwrap()), rejected);
            let provider = if rejected || reset && n == 5 {
                Provider::Healthy
            } else {
                Provider::AlwaysRefuse
            };
            let host = PrivateHost::new(Arc::new(provider), 64);
            let driver = Driver {
                host: Runner::Private(&host),
                seat: queue.0.clone(),
                owner: &owner,
                hold_ms: 1,
                max_tries: 1,
            };
            let result = driver.work(&queue, At(n * 20), &Cancel::default()).await;
            if n == third {
                assert_eq!(
                    result.outcome,
                    Outcome::Committed(Committed::Written(vec![if reset { 6 } else { 3 }]))
                );
            } else if n > third {
                let keys = if reset {
                    ["fourth", "fifth", "sixth"]
                } else {
                    ["first", "next", "third"]
                };
                assert_eq!(
                    result.outcome,
                    Outcome::Halted(keys.map(|k| StepKey(k.into())))
                );
                assert!(result.usage.is_empty());
            } else {
                assert!(!matches!(result.outcome, Outcome::Halted(_)));
            }
        }
    }
}
