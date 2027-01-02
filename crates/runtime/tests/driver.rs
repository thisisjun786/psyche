// SPDX-License-Identifier: AGPL-3.0-only
use psys_outlets::{
    At, BoxFuture, Cancel, Json, Owner, commit::*, model::Usage, outlets::SourceRef, run::*,
};
use psys_runtime::drive::{Driver, Outcome, Runner, seat::FileSeat};
use std::sync::{Arc, Mutex};

#[path = "driver/shortening.rs"]
mod shortening;

struct Script<'a> {
    replies: Mutex<std::vec::IntoIter<PrivateEnd>>,
    during: &'a (dyn Fn() + Send + Sync),
}

impl Host for Script<'_> {
    fn private<'a>(
        &'a self,
        run: Private,
        _: Option<(&'a Step, &'a dyn Looks)>,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Finished> {
        Box::pin(async move {
            (self.during)();
            let end = self
                .replies
                .lock()
                .unwrap()
                .next()
                .expect("unexpected model call");
            let usage = vec![Usage {
                input: Some(run.input.len() as u64),
                output: Some(1),
                model: Some(run.input),
                ..Usage::default()
            }];
            Finished { end, usage }
        })
    }
}

struct Scene {
    dir: tempfile::TempDir,
    owner: Owner,
    cancel: Cancel,
    on_read: bool,
    input: String,
    reduce: fn(&str) -> String,
}

impl Scene {
    async fn new() -> Self {
        let scene = Self {
            dir: tempfile::tempdir().unwrap(),
            owner: Owner::new("app", "reader", "agent").unwrap(),
            cancel: Cancel::default(),
            on_read: false,
            input: "first input".into(),
            reduce: |_| "short".into(),
        };
        scene.seat().start("worker").await.unwrap();
        scene.seat().put(&source()).unwrap();
        scene
    }

    fn seat(&self) -> Arc<FileSeat> {
        Arc::new(FileSeat::open(self.dir.path().join("state")).unwrap())
    }

    fn driver<'a>(&'a self, host: &'a dyn Host) -> Driver<'a> {
        Driver {
            seat: self.seat(),
            host: Runner::Other(host),
            owner: &self.owner,
            hold_ms: 10,
            max_tries: 1,
        }
    }

    async fn run(&self, now: u64, replies: Vec<PrivateEnd>) -> Outcome {
        let script = Script {
            replies: Mutex::new(replies.into_iter()),
            during: &|| {},
        };
        self.driver(&script)
            .work(self, At(now), &self.cancel)
            .await
            .outcome
    }
}

fn source() -> SourceRef {
    SourceRef {
        id: "s".into(),
        revision: 1,
    }
}
fn answer() -> PrivateEnd {
    PrivateEnd::Answer(Json("true".into()))
}
fn proposal(kind: &str) -> Proposal {
    Proposal {
        kind: kind.into(),
        at: At(1),
        body: Json("{}".into()),
        made_from: vec![source()],
    }
}

impl Worker for Scene {
    fn name(&self) -> &str {
        "worker"
    }
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            if !self
                .seat()
                .done(self.name(), owner, 0, 1)
                .await
                .unwrap()
                .is_empty()
            {
                return Ok(None);
            }
            let step = Step {
                engine: self.name().into(),
                owner: owner.clone(),
                key: StepKey("k".into()),
                basis: vec![source()],
                seen: Some(0),
            };
            if now.0 >= 604_800_000 {
                return Ok(Some(Todo::Ready(step, vec![proposal("gap")])));
            }
            let run = |text: &str| Private {
                attempt_ms: None,
                call: None,
                thinking: None,
                max_output: None,
                owner: owner.clone(),
                label: "draw".into(),
                lane: Lane("lane".into()),
                model: "script".into(),
                effort: String::new(),
                instructions: String::new(),
                input: text.into(),
                looks: vec![],
                files: vec![],
                shape: Shape {
                    name: "check".into(),
                    schema: Json("{}".into()),
                    tries: 1,
                },
                urgency: Urgency::Idle,
                limits: Limits {
                    turns: 1,
                    retries: 0,
                    deaths: 0,
                    all_deaths: 0,
                    ms: 500,
                },
            };
            Ok(Some(Todo::Ask(
                step,
                Runs {
                    first: Box::new(run(&self.input)),
                    others: vec![run("second")],
                },
            )))
        })
    }
    fn read(&self, _: &Step, asked: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        if self.on_read {
            self.cancel.cancel();
        }
        let [first, second] = asked else {
            panic!("partial result reached read")
        };
        assert_eq!(second.run.input, "second");
        if first.answer.0 != "true" {
            return Err(WorkerError("bad".into()));
        }
        Ok(vec![proposal(&first.run.input)])
    }
    fn shorter(&self, _: &Step, run: &Private) -> Option<Private> {
        Some(Private {
            input: (self.reduce)(&run.input),
            ..run.clone()
        })
    }
    fn give_up(&self, _: &Step) -> Vec<Proposal> {
        vec![proposal("gave-up")]
    }
}

#[tokio::test(start_paused = true)]
async fn shortened_input_and_all_answers_go_to_one_commit() {
    let scene = Scene::new().await;
    let script = Script {
        replies: Mutex::new(vec![PrivateEnd::TooLong, answer(), answer()].into_iter()),
        during: &|| {},
    };
    let result = scene
        .driver(&script)
        .work(&scene, At(0), &scene.cancel)
        .await;
    assert_eq!(
        result
            .usage
            .into_iter()
            .map(|u| u.model.unwrap())
            .collect::<Vec<_>>(),
        ["first input", "short", "second"]
    );
    assert_eq!(
        scene
            .seat()
            .read("worker", &scene.owner, 0, 10)
            .await
            .unwrap()[0]
            .proposal
            .kind,
        "short"
    );
    assert_eq!(scene.run(1, vec![]).await, Outcome::Quiet);
    scene.seat().withdraw("s").unwrap();
    assert_eq!(scene.run(2, vec![]).await, Outcome::Quiet);
}

#[tokio::test(start_paused = true)]
async fn no_partial_commit_and_no_penalty_for_interruption() {
    let s = Scene::new().await;
    for (end, expected) in [
        (PrivateEnd::Yielded, Outcome::Yielded),
        (PrivateEnd::Cancelled, Outcome::Cancelled),
        (
            PrivateEnd::ModelFailed("later".into()),
            Outcome::ModelFailed("later".into()),
        ),
        (PrivateEnd::LocalPolicyBlock, Outcome::LocalPolicyBlock),
        (PrivateEnd::Unreadable, Outcome::Unreadable),
    ] {
        assert_eq!(s.run(0, vec![answer(), end]).await, expected);
        assert!(
            s.seat()
                .done("worker", &s.owner, 0, 10)
                .await
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(s.run(1499, vec![]).await, Outcome::Held(At(1500)));
    assert_eq!(
        s.run(1500, vec![]).await,
        Outcome::Committed(Committed::Written(vec![1]))
    );
    assert_eq!(
        s.seat().read("worker", &s.owner, 0, 10).await.unwrap()[0]
            .proposal
            .kind,
        "gave-up"
    );
}

#[tokio::test(start_paused = true)]
async fn unchanged_shortening_gives_up_and_one_gap_after_a_week() {
    let s = Scene::new().await;
    s.run(0, vec![PrivateEnd::TooLong, PrivateEnd::TooLong])
        .await;
    assert_eq!(
        s.seat().read("worker", &s.owner, 0, 10).await.unwrap()[0]
            .proposal
            .kind,
        "gave-up"
    );
    let s = Scene::new().await;
    assert_eq!(
        s.run(604_800_000, vec![]).await,
        Outcome::Committed(Committed::Written(vec![1]))
    );
    assert_eq!(s.run(604_800_000, vec![]).await, Outcome::Quiet);
}

#[tokio::test(start_paused = true)]
async fn cancel_during_read_releases_and_withdrawal_prevents_next_send() {
    let mut s = Scene::new().await;
    s.on_read = true;
    assert_eq!(s.run(0, vec![answer(), answer()]).await, Outcome::Cancelled);
    s.cancel = Cancel::default();
    let withdraw = || s.seat().withdraw("s").unwrap();
    let script = Script {
        replies: Mutex::new(vec![answer()].into_iter()),
        during: &withdraw,
    };
    assert_eq!(
        s.driver(&script).work(&s, At(0), &s.cancel).await.outcome,
        Outcome::Refused(Refusal::Withdrawn)
    );
    assert!(
        s.seat()
            .done("worker", &s.owner, 0, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(start_paused = true)]
async fn a_stale_model_answer_releases_the_step_for_immediate_reselection() {
    use psys_outlets::seat_test::block;
    let scene = Scene::new().await;
    let seat = scene.seat();
    let mut step = Step {
        engine: scene.name().into(),
        owner: scene.owner.clone(),
        key: StepKey("peer".into()),
        basis: vec![source()],
        seen: Some(0),
    };
    let Claimed::Yours(peer) = seat.claim(step.clone(), At(0), 100, 1).await.unwrap() else {
        panic!("expected peer lease");
    };
    let peer = Mutex::new(Some(peer));
    let script = Script {
        replies: Mutex::new(vec![answer(), answer()].into_iter()),
        during: &|| {
            if let Some(lease) = peer.lock().unwrap().take() {
                assert_eq!(
                    block(seat.commit(lease, vec![proposal("peer")])).unwrap(),
                    Committed::Written(vec![1])
                );
            }
        },
    };
    let result = scene
        .driver(&script)
        .work(&scene, At(0), &scene.cancel)
        .await;
    assert_eq!(
        result.outcome,
        Outcome::Committed(Committed::Refused(Refusal::Changed))
    );
    step.key = StepKey("k".into());
    step.seen = Some(1);
    // Reopen before the original hold expires. With one allowed attempt,
    // either a surviving lease or a charged retry would block this claim.
    let retry = scene.seat().claim(step, At(1), 100, 1).await.unwrap();
    assert!(matches!(retry, Claimed::Yours(_)), "retry={retry:?}");
}

#[tokio::test(start_paused = true)]
async fn an_uncertain_finish_does_not_release_or_replay_the_attempt() {
    let scene = Scene::new().await;
    let seat = scene.seat();
    let Some(Todo::Ask(step, _)) = scene.next(&scene.owner, At(0)).await.unwrap() else {
        panic!("expected model request");
    };
    let Claimed::Yours(claim) = seat.claim(step.clone(), At(0), 100, 1).await.unwrap() else {
        panic!("expected lease");
    };
    let result = claim
        .commit_with(seat.as_ref(), |_, _| {
            Box::pin(async { Err(Unsure("missing receipt".into())) })
        })
        .await;
    assert_eq!(result.unwrap_err().0, "missing receipt");
    assert_eq!(
        seat.claim(step.clone(), At(1), 100, 1).await.unwrap(),
        Claimed::Held(At(100))
    );
    assert!(matches!(
        seat.claim(step, At(100), 100, 1).await.unwrap(),
        Claimed::GiveUp(_)
    ));
}
