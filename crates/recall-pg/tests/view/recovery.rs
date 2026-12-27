// SPDX-License-Identifier: MIT
use super::*;
use psyche_cognition::mind::{
    engine::{Engine, NAME, kind},
    recall::MemoryView,
};
use psyche_outlets::{
    At, BoxFuture, Cancel, Embed, Json, PortError, Use,
    commit::{Claimed, Commit, Committed, Proposal, Step, StepKey, Unsure},
    outlets::{Cx, Heard, HeardIn, Plug, SourceRef},
    past::{By, Line, Past, Stretch, What},
};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::Notify;

#[path = "../../../cognition/src/moirai/seat.rs"]
pub mod seat;
mod crash {
    pub fn pause(_: &std::path::Path) {
        panic!("unexpected commit pause")
    }
}

struct Journal;
fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}
impl Past for Journal {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async { Ok(vec![(source("talk"), At(1))]) })
    }
    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        id: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move {
            Ok(Some(Stretch {
                source: id.clone(),
                session: "one".into(),
                lines: vec![Line {
                    source: source("letter"),
                    at: At(1),
                    utc_offset_min: None,
                    of: None,
                    what: What::Said {
                        by: By::Person,
                        text: "Depot records".into(),
                    },
                }],
            }))
        })
    }
}

#[derive(Default)]
struct Model {
    count: AtomicUsize,
    entered: Notify,
    release: Notify,
    pause: bool,
    pause_after: usize,
}
impl Embed for Model {
    fn name(&self) -> &str {
        "test"
    }
    fn dims(&self) -> usize {
        2
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        Box::pin(async move {
            if purpose == Use::Stored {
                let completed = self.count.fetch_add(texts.len(), Ordering::SeqCst);
                if self.pause && completed >= self.pause_after {
                    self.entered.notify_one();
                    self.release.notified().await;
                }
            }
            Ok(vec![vec![1., 0.]; texts.len()])
        })
    }
}

struct Fixture {
    dir: PathBuf,
    seat: Arc<seat::Seat>,
    view: Arc<dyn View>,
    owner: Owner,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).unwrap();
    }
}
impl Fixture {
    async fn new(view: Arc<dyn View>, label: &str) -> Self {
        let owner = Owner::new("test", label, "engine").unwrap();
        view.clear(&owner).await.unwrap();
        let dir = std::env::temp_dir().join(format!("recovery-{}-{label}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let seat = Arc::new(seat::Seat::open(&dir));
        seat.start(NAME).await.unwrap();
        seat.put(&source("letter"));
        let step = Step {
            owner: owner.clone(),
            engine: NAME.into(),
            key: StepKey("draw".into()),
            basis: vec![source("letter")],
            seen: None,
        };
        let Claimed::Yours(lease) = seat.claim(step, At(1), 100, 3).await.unwrap() else {
            panic!()
        };
        let proposal = Proposal {
            kind: kind::CLAIM.into(),
            at: At(1),
            made_from: vec![source("letter")],
            body: Json(serde_json::to_string(&fact("Depot", "letter")).unwrap()),
        };
        assert!(matches!(
            seat.commit(lease, vec![proposal]).await.unwrap(),
            Committed::Written(_)
        ));
        Self {
            dir,
            seat,
            view,
            owner,
        }
    }
    fn open(&self, model: Arc<Model>) -> Engine {
        Engine::new(
            self.seat.clone(),
            Arc::new(Journal),
            self.view.clone(),
            "test".into(),
        )
        .with_embed(model)
    }
    async fn note(&self, worker: &Engine) {
        let input = HeardIn {
            owner: self.owner.clone(),
            session: "new".into(),
            words: "Depot".into(),
        };
        let cx = Cx {
            now: At(1),
            deadline: At(5000),
            utc_offset_min: None,
            cancel: Cancel::default(),
        };
        assert!(
            !Plug::<Heard>::at(worker, &input, &cx)
                .await
                .unwrap()
                .is_empty()
        );
    }
    async fn late(&self) {
        let model = Arc::new(Model {
            pause: true,
            ..Model::default()
        });
        self.note(&self.open(model.clone())).await;
        assert_eq!(model.count.load(Ordering::SeqCst), 2);
        assert_eq!(self.hits().await, 0);
    }
    async fn hits(&self) -> usize {
        self.view
            .by_meaning(&self.owner, &[1., 0.], Scope::default(), 10)
            .await
            .unwrap()
            .len()
    }
    async fn follow(&self) -> usize {
        let model = Arc::new(Model::default());
        self.open(model.clone())
            .follow(&self.owner, &Cancel::default())
            .await
            .unwrap();
        model.count.load(Ordering::SeqCst)
    }
}

async fn rested(f: Fixture) {
    assert_eq!(f.follow().await, 2);
    assert_eq!(f.hits().await, 2);
    assert_eq!(f.follow().await, 0);
}
async fn late(f: Fixture) {
    f.late().await;
    assert_eq!(f.follow().await, 2);
    assert_eq!(f.hits().await, 2);
    assert_eq!(f.follow().await, 0);
}
async fn interrupted(f: Fixture) {
    f.late().await;
    let model = Arc::new(Model {
        pause: true,
        ..Model::default()
    });
    let worker = f.open(model.clone());
    let cancel = Cancel::default();
    tokio::select! {
        _ = worker.follow(&f.owner,&cancel) => panic!("did not attempt recovery"),
        _ = model.entered.notified() => {}
    }
    assert_eq!(f.hits().await, 0);
    assert_eq!(f.follow().await, 2);
    assert_eq!(f.hits().await, 2);
}
async fn paged(f: Fixture) {
    f.late().await;
    let lines: Vec<_> = (1..=255).map(|i| line(&format!("extra-{i}"), i)).collect();
    let mark = f.view.mark(&f.owner).await.unwrap();
    assert!(
        f.view
            .supplement(&f.owner, mark, &lines, &[])
            .await
            .unwrap()
    );
    let model = Arc::new(Model {
        pause: true,
        pause_after: 256,
        ..Model::default()
    });
    let worker = f.open(model.clone());
    let cancel = Cancel::default();
    tokio::select! {
        _ = worker.follow(&f.owner,&cancel) => panic!("did not reach the second page"),
        _ = model.entered.notified() => {}
    }
    assert_eq!(f.view.missing(&f.owner, None, 257).await.unwrap().len(), 1);
    assert_eq!(f.follow().await, 1);
    assert_eq!(f.follow().await, 0);
}
async fn withdrawn(f: Fixture) {
    f.late().await;
    let model = Arc::new(Model {
        pause: true,
        ..Model::default()
    });
    let worker = f.open(model.clone());
    let cancel = Cancel::default();
    let (result, ()) = tokio::join!(worker.follow(&f.owner, &cancel), async {
        model.entered.notified().await;
        f.seat.withdraw("letter");
        model.release.notify_one();
    });
    result.unwrap();
    assert_eq!(
        worker
            .recall_view(&f.owner)
            .await
            .unwrap()
            .by_meaning(&f.owner, &[1., 0.], Scope::default(), 10)
            .await
            .unwrap()
            .len(),
        0
    );
    assert_eq!(f.follow().await, 0);
    assert!(
        f.view
            .by_words(&f.owner, "Depot", Scope::default(), 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(f.hits().await, 0);
}
async fn concurrent(f: Fixture) {
    f.late().await;
    let model = Arc::new(Model {
        pause: true,
        ..Model::default()
    });
    let worker = f.open(model.clone());
    let cancel = Cancel::default();
    let (result, ()) = tokio::join!(worker.follow(&f.owner, &cancel), async {
        model.entered.notified().await;
        // A note on the same engine must not wait on or retry the paused page.
        f.note(&worker).await;
        assert_eq!(model.count.load(Ordering::SeqCst), 2);
        assert_eq!(f.follow().await, 2);
        model.release.notify_one();
    });
    result.unwrap();
    assert_eq!(f.follow().await, 0);
    assert_eq!(f.hits().await, 2);
}

macro_rules! both {
    ($test:ident,$memory:ident,$pg:ident) => {
        #[tokio::test]
        async fn $memory() {
            $test(Fixture::new(Arc::new(MemoryView::default()), stringify!($memory)).await).await;
        }
        #[tokio::test]
        #[ignore = "requires a disposable PostgreSQL database with vector"]
        async fn $pg() {
            $test(
                Fixture::new(
                    Arc::new(PgView::new(pool(), 2).await.unwrap()),
                    stringify!($pg),
                )
                .await,
            )
            .await;
        }
    };
}
both!(rested, memory_skips_stored, pg_skips_stored);
both!(late, memory_late_reopens, pg_late_reopens);
both!(interrupted, memory_resumes, pg_resumes);
both!(paged, memory_partial_page, pg_partial_page);
both!(withdrawn, memory_withdraws, pg_withdraws);
both!(concurrent, memory_race, pg_race);
