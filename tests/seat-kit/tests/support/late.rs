// SPDX-License-Identifier: MIT
//! A server keeps a request after its client dies. The next operation
//! releases it at a deterministic point on either side of takeover.
use super::*;
use psyche_outlets::BoxFuture;
use psyche_runtime::drive::seat::FileSeat;
use std::sync::{
    Mutex,
    mpsc::{SyncSender, sync_channel},
};
use tokio::runtime::Builder;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Request {
    Batch,
    IgnoreFence,
    Withdraw,
}

struct Permit {
    replacement: Option<Claim>,
    published: SyncSender<()>,
}

struct Client {
    seat: FileSeat,
    request: Request,
    finish: Mutex<Option<SyncSender<Permit>>>,
}

impl Client {
    fn release_request(&self, replacement: Option<Claim>) {
        if let Some(finish) = self.finish.lock().unwrap().take() {
            let (published, wait) = sync_channel(0);
            finish
                .send(Permit {
                    replacement,
                    published,
                })
                .unwrap();
            wait.recv().unwrap();
        }
    }
}

impl Bench for Client {
    fn seat(&self) -> &dyn Commit {
        self
    }
    fn reopen(&mut self) {
        unreachable!()
    }
    fn put(&self, _: &SourceRef) {
        unreachable!()
    }
    fn withdraw(&self, id: &str) {
        self.release_request(None);
        self.seat.withdraw(id).unwrap();
    }

    // The file seat waits for its lock on a Tokio timer.
    fn block<T>(&self, future: BoxFuture<'_, T>) -> T {
        timed(future)
    }
}

fn timed<T>(future: impl Future<Output = T>) -> T {
    Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(future)
}

impl Commit for Client {
    fn claim(
        &self,
        step: Step,
        now: At,
        hold: u64,
        tries: u8,
    ) -> BoxFuture<'_, Result<Claimed, Unsure>> {
        Box::pin(async move {
            if self.request == Request::Batch {
                self.release_request(None);
            }
            let result = self.seat.claim(step, now, hold, tries).await?;
            if self.request == Request::IgnoreFence {
                let Claimed::Yours(c) = &result else {
                    panic!("expected takeover")
                };
                // Model a server that authorizes the old request with the new fence.
                self.release_request(Some(Claim::issue(
                    c.step().clone(),
                    c.generation(),
                    c.fence(),
                )));
            }
            Ok(result)
        })
    }

    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        if self.request == Request::Withdraw {
            self.release_request(None);
        }
        self.seat.fallen(sources)
    }

    fn read<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        self.seat.read(engine, owner, after, limit)
    }
    fn done<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
        self.seat.done(engine, owner, after, limit)
    }
    fn commit(
        &self,
        c: Claim,
        proposals: Vec<Proposal>,
    ) -> BoxFuture<'_, Result<Committed, Unsure>> {
        self.seat.commit(c, proposals)
    }
    fn release(&self, c: Claim) -> BoxFuture<'_, Result<(), Unsure>> {
        self.seat.release(c)
    }
    fn fallen_since(
        &self,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<(u64, SourceRef)>, Unsure>> {
        self.seat.fallen_since(after, limit)
    }
    fn start<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.seat.start(engine)
    }
    fn stop<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.seat.stop(engine)
    }
}

fn run(request: Request) {
    let work = || step("once", &[]);
    if let Some(dir) = process::child_dir() {
        if request == Request::Withdraw {
            process::pause("withdraw journal");
        }
        let seat = FileSeat::open(dir.join("seat")).unwrap();
        let Claimed::Yours(c) = timed(seat.claim(work(), At(0), 100, 3)).unwrap() else {
            panic!("expected a fresh claim")
        };
        process::pause(&format!("{} {}", c.generation(), c.fence()));
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seat");
    let (finish, wait) = sync_channel(0);
    let initial = Client {
        seat: FileSeat::open(&path).unwrap(),
        request,
        finish: Mutex::new(None),
    };
    if request == Request::Withdraw {
        visibility::fill(&initial);
    } else {
        start(&initial);
    }
    let original = rows(&initial, 0);
    drop(initial);
    let worker = process::Worker::spawn(dir.path(), "during");
    let message = worker.event();
    let server = FileSeat::open(&path).unwrap();
    std::thread::scope(|scope| {
        let helper = scope.spawn(move || {
            let Ok(Permit {
                replacement,
                published,
            }) = wait.recv()
            else {
                return;
            };
            match request {
                Request::Withdraw => server
                    .withdraw(message.strip_prefix("withdraw ").unwrap())
                    .unwrap(),
                Request::Batch | Request::IgnoreFence => {
                    let (generation, fence) = message.split_once(' ').unwrap();
                    let old =
                        Claim::issue(work(), generation.parse().unwrap(), fence.parse().unwrap());
                    let result =
                        timed(server.commit(replacement.unwrap_or(old), recovery::batch_payload()))
                            .unwrap();
                    assert!(matches!(result, Committed::Written(_)));
                }
            }
            eprintln!("{request:?} published after reopen");
            published.send(()).unwrap();
        });
        worker.kill();
        let client = Client {
            seat: FileSeat::open(&path).unwrap(),
            request,
            finish: Mutex::new(Some(finish)),
        };
        let outcome = process::Outcome {
            phase: "during".into(),
            receipt: None,
        };
        if request == Request::Withdraw {
            visibility::settle(&client, outcome, &original);
        } else {
            let ids = recovery::settle(&client, outcome, &mut recovery::batch_payload());
            assert_eq!(ids, [1, 2, 3]);
        }
        drop(client);
        helper.join().unwrap();
    });
}

#[test]
fn batch_finishes_before_reclaim() {
    run(Request::Batch);
}

#[test]
fn withdrawal_finishes_on_retry() {
    run(Request::Withdraw);
}

#[test]
#[should_panic(expected = "publication after reclaim")]
fn batch_finishes_after_reclaim() {
    run(Request::IgnoreFence);
}
