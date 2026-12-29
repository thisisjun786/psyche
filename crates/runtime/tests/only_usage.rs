// SPDX-License-Identifier: AGPL-3.0-only
//! The provider counts the input and then the line breaks or falls silent. Not one word of an answer came, so the source
//! is not to blame and must not be given up.
mod common;

use psyche_outlets::{commit::*, model::*, run::*, *};
use psyche_runtime::{
    drive::{Driver, Outcome, Runner, seat::FileSeat},
    host::private::PrivateHost,
};
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering::SeqCst},
};
fn who() -> Owner {
    Owner::new("app", "p", "a").unwrap()
}
#[derive(Clone, Copy)]
enum Bad {
    Breaks,
    Hangs,
    LaterUntilRecovery,
}
struct Fake {
    bad: Bad,
    calls: Arc<AtomicU32>,
}
struct Pieces(std::vec::IntoIter<Result<Piece, ModelError>>, bool);
impl Answering for Pieces {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        let n = self.0.next();
        let hang = n.is_none() && self.1;
        Box::pin(async move {
            if hang {
                std::future::pending::<()>().await
            }
            n
        })
    }
}
impl Model for Fake {
    fn wire(&self, r: &Request) -> Result<Wire, ModelError> {
        common::render(r)
    }
    fn send<'a>(
        &'a self,
        w: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let attempt = self.calls.fetch_add(1, SeqCst);
            let good = vec![Ok(Piece::Text("{}".into())), Ok(Piece::End(Stop::Done))];
            let first = common::input(w) == "step-0";
            Ok(Box::new(Pieces(
                if !first {
                    good
                } else {
                    match self.bad {
                        Bad::LaterUntilRecovery if attempt < 8 => {
                            return Err(ModelError::Later { after_ms: Some(1) });
                        }
                        Bad::LaterUntilRecovery => good,
                        Bad::Breaks | Bad::Hangs => vec![Ok(Piece::Usage(Usage {
                            input: Some(9),
                            ..Usage::default()
                        }))],
                    }
                }
                .into_iter(),
                first && matches!(self.bad, Bad::Hangs),
            )) as Box<dyn Answering>)
        })
    }
}
struct Two {
    seat: Arc<dyn Commit>,
}
impl Two {
    fn step(&self, n: usize) -> Step {
        Step {
            engine: "two".into(),
            owner: who(),
            key: StepKey(n.to_string()),
            basis: vec![],
            seen: None,
        }
    }
}
fn says(kind: &str) -> Proposal {
    Proposal {
        kind: kind.into(),
        at: At(1),
        body: Json("{}".into()),
        made_from: vec![],
    }
}
impl Worker for Two {
    fn name(&self) -> &str {
        "two"
    }
    fn next<'a>(&'a self, o: &'a Owner, _: At) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            let n = self
                .seat
                .done("two", o, 0, 9)
                .await
                .map_err(|e| WorkerError(e.0))?
                .len();
            if n > 1 {
                return Ok(None);
            }
            let schema = r#"{"type":"object"}"#;
            Ok(Some(Todo::Ask(
                self.step(n),
                Runs::one(Private {
                    attempt_ms: None,
                    call: None,
                    thinking: None,
                    max_output: None,
                    owner: who(),
                    label: "l".into(),
                    lane: Lane("l".into()),
                    model: "m".into(),
                    effort: "e".into(),
                    instructions: "i".into(),
                    input: format!("step-{n}"),
                    looks: vec![],
                    shape: Shape {
                        name: "s".into(),
                        schema: Json(schema.into()),
                        tries: 2,
                    },
                    urgency: Urgency::Work,
                    limits: Limits {
                        turns: 9,
                        retries: 1,
                        deaths: 2,
                        all_deaths: 2,
                        ms: 60_000,
                    },
                }),
            )))
        })
    }
    fn read(&self, _: &Step, _: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        Ok(vec![says("memory")])
    }
    fn shorter(&self, _: &Step, _: &Private) -> Option<Private> {
        None
    }
    fn give_up(&self, _: &Step) -> Vec<Proposal> {
        vec![says("none")]
    }
}
async fn nothing_is_given_up(bad: Bad) {
    let dir = tempfile::tempdir().unwrap();
    let seat = Arc::new(FileSeat::open(dir.path().join("seat.json")).unwrap());
    seat.start("two").await.unwrap();
    let calls = Arc::new(AtomicU32::new(0));
    let host = PrivateHost::new(
        Arc::new(Fake {
            bad,
            calls: calls.clone(),
        }),
        99,
    );
    let owner = who();
    let driver = Driver {
        seat: seat.clone(),
        host: Runner::Private(&host),
        owner: &owner,
        hold_ms: 10,
        max_tries: 3,
    };
    let worker = Two { seat: seat.clone() };
    let mut last = Outcome::Quiet;
    for wake in 0..12u64 {
        let work = driver
            .work(&worker, At(1000 + wake * 120_001), &Cancel::default())
            .await;
        assert!(!work.usage.is_empty());
        assert!(work.usage.iter().all(|u| u.input == Some(9)));
        last = work.outcome;
        assert!(matches!(last, Outcome::ModelFailed(_)));
        if last == Outcome::Quiet {
            break;
        }
    }
    let kinds: Vec<_> = seat
        .read("two", &owner, 0, 9)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.proposal.kind)
        .collect();
    assert_eq!(
        kinds,
        [""; 0],
        "after 12 wakes and {} model calls, last {last:?}",
        calls.load(SeqCst)
    );
}
#[tokio::test(start_paused = true)]
async fn only_a_count_and_then_the_line_breaks() {
    nothing_is_given_up(Bad::Breaks).await
}
#[tokio::test(start_paused = true)]
async fn only_a_count_and_then_silence() {
    nothing_is_given_up(Bad::Hangs).await
}

#[tokio::test(start_paused = true)]
async fn exhausted_later_retries_refund_the_claim_until_the_gateway_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seat");
    let owner = who();
    let calls = Arc::new(AtomicU32::new(0));
    let host = PrivateHost::new(
        Arc::new(Fake {
            bad: Bad::LaterUntilRecovery,
            calls: calls.clone(),
        }),
        99,
    );
    FileSeat::open(&path).unwrap().start("two").await.unwrap();
    // Reopen and wake before the previous lease could expire. One charged
    // claim would either leave the lease held or force an immediate give-up.
    for wake in 0..=4 {
        let seat = Arc::new(FileSeat::open(&path).unwrap());
        let worker = Two { seat: seat.clone() };
        let driver = Driver {
            seat: seat.clone(),
            host: Runner::Private(&host),
            owner: &owner,
            hold_ms: 10,
            max_tries: 1,
        };
        let work = driver
            .work(&worker, At(1000 + wake), &Cancel::default())
            .await;
        let rows = seat.read("two", &owner, 0, 9).await.unwrap();
        if wake < 4 {
            assert_eq!(
                work.outcome,
                Outcome::ModelFailed("model retries exhausted".into())
            );
            assert_eq!(work.usage, [Usage::default(), Usage::default()]);
            assert!(rows.is_empty());
            assert!(seat.done("two", &owner, 0, 9).await.unwrap().is_empty());
        } else {
            assert_eq!(
                work.outcome,
                Outcome::Committed(Committed::Written(vec![1]))
            );
            assert_eq!(work.usage.len(), 1);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].key, StepKey("0".into()));
            assert_eq!(rows[0].proposal.kind, "memory");
        }
    }
    assert_eq!(calls.load(SeqCst), 9);
}
