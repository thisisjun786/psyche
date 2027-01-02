// SPDX-License-Identifier: AGPL-3.0-only
//! A step whose answer can never be used must be given up, so that the next one gets its turn.
mod common;

use psys_outlets::{commit::*, model::*, run::*, *};
use psys_runtime::{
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
    CutOff,
    UnknownTool,
    CallAtEnd,
    Refuses,
    Schema,
    Prose,
}
struct Fake {
    bad: Bad,
    calls: Arc<AtomicU32>,
}
struct Pieces(std::vec::IntoIter<Result<Piece, ModelError>>);
impl Answering for Pieces {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        let n = self.0.next();
        Box::pin(async move { n })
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
            self.calls.fetch_add(1, SeqCst);
            let good = vec![Ok(Piece::Text("{}".into())), Ok(Piece::End(Stop::Done))];
            let call = Block::Call {
                item_id: None,
                id: "x".into(),
                tool: "no_such_tool".into(),
                args: Json("{}".into()),
            };
            let first = common::input(w) == "step-0";
            Ok(Box::new(Pieces(
                if !first {
                    good
                } else {
                    match self.bad {
                        Bad::CutOff => {
                            vec![Ok(Piece::Text("{".into())), Ok(Piece::End(Stop::CutOff))]
                        }
                        Bad::UnknownTool => {
                            vec![Ok(Piece::Block(call)), Ok(Piece::End(Stop::Calls))]
                        }
                        Bad::CallAtEnd => vec![Ok(Piece::Block(call)), Ok(Piece::End(Stop::Done))],
                        Bad::Refuses => vec![Ok(Piece::End(Stop::Refused))],
                        Bad::Prose => {
                            vec![Ok(Piece::Text("sorry".into())), Ok(Piece::End(Stop::Done))]
                        }
                        Bad::Schema => good,
                    }
                }
                .into_iter(),
            )) as Box<dyn Answering>)
        })
    }
}
struct Two {
    seat: Arc<dyn Commit>,
    bad: Bad,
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
            let schema = if n == 0 && matches!(self.bad, Bad::Schema) {
                r#"{"type":7}"#
            } else {
                r#"{"type":"object"}"#
            };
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
                    files: vec![],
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
async fn both_get_done(bad: Bad) {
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
    let worker = Two {
        seat: seat.clone(),
        bad,
    };
    let mut last = Outcome::Quiet;
    for wake in 0..12u64 {
        last = driver
            .work(&worker, At(1000 + wake * 120_000), &Cancel::default())
            .await
            .outcome;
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
        ["none", "memory"],
        "after 12 wakes and {} model calls, last {last:?}",
        calls.load(SeqCst)
    );
}
#[tokio::test(start_paused = true)]
async fn prose_instead_of_json() {
    both_get_done(Bad::Prose).await
}
#[tokio::test(start_paused = true)]
async fn an_answer_always_cut_off() {
    both_get_done(Bad::CutOff).await
}
#[tokio::test(start_paused = true)]
async fn a_tool_that_does_not_exist() {
    both_get_done(Bad::UnknownTool).await
}
#[tokio::test(start_paused = true)]
async fn a_call_in_a_finished_answer() {
    both_get_done(Bad::CallAtEnd).await
}
#[tokio::test(start_paused = true)]
async fn content_the_provider_refuses() {
    both_get_done(Bad::Refuses).await
}
#[tokio::test(start_paused = true)]
async fn a_schema_that_is_not_one() {
    both_get_done(Bad::Schema).await
}
#[tokio::test]
async fn a_clock_set_back_does_not_hold_a_step_for_a_year() {
    const YEAR: u64 = 31_536_000_000;
    let dir = tempfile::tempdir().unwrap();
    let seat = FileSeat::open(dir.path().join("seat.json")).unwrap();
    seat.start("two").await.unwrap();
    let step = Two {
        seat: Arc::new(FileSeat::open(dir.path().join("other.json")).unwrap()),
        bad: Bad::Prose,
    }
    .step(0);
    let Claimed::Yours(dead) = seat.claim(step.clone(), At(2 * YEAR), 10, 3).await.unwrap() else {
        panic!()
    };
    drop(dead);
    let again = seat.claim(step, At(YEAR), 10, 3).await.unwrap();
    assert!(matches!(again, Claimed::Yours(_)), "{again:?}");
}
