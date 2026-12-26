// SPDX-License-Identifier: MIT
use super::*;
use psyche_runtime::drive::{Disposition, DriverSeat};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

// A store whose source lookup is never ready on the first poll.
struct Delayed(Arc<FileSeat>, AtomicUsize, Duration);

impl Commit for Delayed {
    fn claim(
        &self,
        s: Step,
        now: At,
        hold: u64,
        max: u8,
    ) -> BoxFuture<'_, Result<Claimed, Unsure>> {
        self.0.claim(s, now, hold, max)
    }
    fn release(&self, c: Claim) -> BoxFuture<'_, Result<(), Unsure>> {
        self.0.release(c)
    }
    fn commit(&self, c: Claim, p: Proposal) -> BoxFuture<'_, Result<Committed, Unsure>> {
        self.0.commit(c, p)
    }
    fn read<'a>(
        &'a self,
        e: &'a str,
        o: &'a Owner,
        a: u64,
        n: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        self.0.read(e, o, a, n)
    }
    fn done<'a>(
        &'a self,
        e: &'a str,
        o: &'a Owner,
        a: u64,
        n: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
        self.0.done(e, o, a, n)
    }
    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Box::pin(async move {
            tokio::task::yield_now().await;
            if self.1.fetch_add(1, Ordering::SeqCst) == 2 && !self.2.is_zero() {
                tokio::time::advance(self.2).await;
            }
            self.0.fallen(sources).await
        })
    }
    fn stop<'a>(&'a self, e: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.0.stop(e)
    }
    fn start<'a>(&'a self, e: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.0.start(e)
    }
}

impl DriverSeat for Delayed {
    fn retry_allowed<'a>(&'a self, claim: &'a Claim) -> BoxFuture<'a, Result<bool, Unsure>> {
        self.0.retry_allowed(claim)
    }

    fn halted<'a>(
        &'a self,
        e: &'a str,
        o: &'a Owner,
    ) -> BoxFuture<'a, Result<Option<[StepKey; 3]>, Unsure>> {
        self.0.halted(e, o)
    }
    fn resume<'a>(&'a self, e: &'a str, o: &'a Owner) -> BoxFuture<'a, Result<(), Unsure>> {
        self.0.resume(e, o)
    }
    fn finish_step(
        &self,
        c: Claim,
        p: Proposal,
        d: Disposition,
    ) -> BoxFuture<'_, Result<Committed, Unsure>> {
        self.0.finish_step(c, p, d)
    }
}

async fn long_scene() -> Scene {
    let mut s = Scene::new().await;
    s.input = "x".repeat(100);
    s.reduce = |input| input[input.len() / 2..].into();
    s
}

async fn repeated(delayed: bool) {
    let s = long_scene().await;
    let mut replies = vec![PrivateEnd::TooLong; 4];
    replies.extend([answer(), answer()]);
    let script = Script {
        replies: Mutex::new(replies.into_iter()),
        during: &|| {},
    };
    let mut driver = s.driver(&script);
    let slow = Arc::new(Delayed(s.seat(), AtomicUsize::new(0), Duration::ZERO));
    if delayed {
        driver.seat = slow.clone();
    }
    let result = driver.work(&s, At(0), &s.cancel).await;
    assert_eq!(result.outcome, Outcome::Committed(Committed::Written(1)));
    let rows = s.seat().read("worker", &s.owner, 0, 2).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].proposal.kind, "xxxxxxx");
    let counts: Vec<_> = result.usage.iter().map(|u| (u.input, u.output)).collect();
    assert_eq!(counts, [100, 50, 25, 13, 7, 6].map(|n| (Some(n), Some(1))));
    if delayed {
        assert_eq!(slow.1.load(Ordering::SeqCst), 6);
    }
}

#[tokio::test]
async fn repeat_until_the_request_fits() {
    repeated(false).await;
}

#[tokio::test]
async fn wait_for_sources_before_every_retry() {
    repeated(true).await;
}

#[tokio::test]
async fn withdrawal_between_shortened_calls_prevents_another_send() {
    let s = long_scene().await;
    let calls = AtomicUsize::new(0);
    let during = || {
        if calls.fetch_add(1, Ordering::SeqCst) == 1 {
            s.seat().withdraw("s").unwrap();
        }
    };
    let script = Script {
        replies: Mutex::new(vec![PrivateEnd::TooLong; 2].into_iter()),
        during: &during,
    };
    let mut driver = s.driver(&script);
    driver.seat = Arc::new(Delayed(s.seat(), AtomicUsize::new(0), Duration::ZERO));
    let work = driver.work(&s, At(0), &s.cancel).await;
    assert_eq!(work.outcome, Outcome::Refused(Refusal::Withdrawn));
    assert_eq!(work.usage.len(), 2);
    assert!(
        s.seat()
            .done("worker", &s.owner, 0, 1)
            .await
            .unwrap()
            .is_empty()
    );
}

struct Timed(Mutex<Vec<u64>>);

impl Host for Timed {
    fn private<'a>(
        &'a self,
        run: Private,
        _: Option<(&'a Step, &'a dyn Looks)>,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Finished> {
        Box::pin(async move {
            self.0.lock().unwrap().push(run.limits.ms);
            let end = if run.input.len() > 25 {
                tokio::time::advance(Duration::from_millis(400)).await;
                PrivateEnd::TooLong
            } else {
                answer()
            };
            Finished {
                end,
                usage: vec![Usage::default()],
            }
        })
    }
}

#[tokio::test(start_paused = true)]
async fn shortened_calls_pay_for_source_checks_and_reserve_the_next_run() {
    // Two 500 ms runs share 1500 ms. After two 400 ms calls, the
    // first run has 200 ms left, including its third source lookup.
    for (micros, expected, kind) in [
        (50_001, vec![500, 500, 149, 500], "x".repeat(25)),
        (199_001, vec![500, 500], "gave-up".into()),
        (700_000, vec![500, 500], "gave-up".into()),
    ] {
        let s = long_scene().await;
        let host = Timed(Mutex::default());
        let mut driver = s.driver(&host);
        driver.seat = Arc::new(Delayed(
            s.seat(),
            AtomicUsize::new(0),
            Duration::from_micros(micros),
        ));
        let work = driver.work(&s, At(0), &s.cancel).await;
        assert_eq!(work.outcome, Outcome::Committed(Committed::Written(1)));
        assert_eq!(*host.0.lock().unwrap(), expected);
        assert_eq!(work.usage.len(), expected.len());
        let rows = s.seat().read("worker", &s.owner, 0, 2).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].proposal.kind, kind);
    }
}

#[tokio::test]
async fn engine_restart_fences_the_next_shortened_send() {
    let s = long_scene().await;
    let calls = AtomicUsize::new(0);
    let during = || {
        if calls.fetch_add(1, Ordering::SeqCst) == 1 {
            let seat = s.seat();
            psyche_outlets::seat_test::block(seat.stop("worker")).unwrap();
            psyche_outlets::seat_test::block(seat.start("worker")).unwrap();
        }
    };
    let script = Script {
        replies: Mutex::new(vec![PrivateEnd::TooLong; 2].into_iter()),
        during: &during,
    };
    let work = s.driver(&script).work(&s, At(0), &s.cancel).await;
    assert_eq!(work.outcome, Outcome::Refused(Refusal::Stopped));
    assert_eq!(work.usage.len(), 2);
    assert_eq!(
        s.run(0, vec![answer(), answer()]).await,
        Outcome::Committed(Committed::Written(1))
    );
}

#[tokio::test]
async fn stop_before_the_next_shortening_refunds_the_claim() {
    let mut s = long_scene().await;
    let calls = AtomicUsize::new(0);
    let work = {
        let during = || {
            if calls.fetch_add(1, Ordering::SeqCst) == 2 {
                s.cancel.cancel();
            }
        };
        let script = Script {
            replies: Mutex::new(vec![PrivateEnd::TooLong; 3].into_iter()),
            during: &during,
        };
        s.driver(&script).work(&s, At(0), &s.cancel).await
    };
    assert_eq!(work.outcome, Outcome::Cancelled);
    assert_eq!(work.usage.len(), 3);
    assert!(
        s.seat()
            .done("worker", &s.owner, 0, 1)
            .await
            .unwrap()
            .is_empty()
    );
    s.cancel = Cancel::default();
    assert_eq!(
        s.run(0, vec![answer(), answer()]).await,
        Outcome::Committed(Committed::Written(1))
    );
    assert_eq!(
        s.seat().read("worker", &s.owner, 0, 1).await.unwrap()[0]
            .proposal
            .kind,
        s.input
    );
}

#[tokio::test]
async fn budget_is_shared_even_when_every_reduction_makes_progress() {
    let mut s = long_scene().await;
    s.reduce = |text| text[1..].into();
    let mut replies = vec![PrivateEnd::TooLong; 11];
    replies.extend([answer(), PrivateEnd::TooLong, PrivateEnd::TooLong]);
    let script = Script {
        replies: Mutex::new(replies.into_iter()),
        during: &|| {},
    };
    let work = s.driver(&script).work(&s, At(0), &s.cancel).await;
    assert_eq!(work.usage.len(), 14);
    assert_eq!(work.outcome, Outcome::Committed(Committed::Written(1)));
    assert_eq!(
        s.seat().read("worker", &s.owner, 0, 1).await.unwrap()[0]
            .proposal
            .kind,
        "gave-up"
    );
}
