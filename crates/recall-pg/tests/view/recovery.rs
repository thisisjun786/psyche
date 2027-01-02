// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_cognition::mind::{
    engine::{Engine, NAME, kind},
    recall::MemoryView,
};
use psys_outlets::{
    At, BoxFuture, Cancel, Embed, Json, PortError, Use,
    commit::{Claimed, Commit, Committed, Proposal, Step, StepKey, Unsure},
    outlets::{Cx, Heard, HeardIn, OpeningIn, Plug, SourceRef},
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
    other: bool,
    wider: bool,
    asked: AtomicUsize,
    count: AtomicUsize,
    entered: Notify,
    release: Notify,
    pause: bool,
    pause_after: usize,
}
impl Embed for Model {
    fn name(&self) -> &str {
        if self.other { "other" } else { "test" }
    }
    fn dims(&self) -> usize {
        if self.wider { 3 } else { 2 }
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
            } else {
                self.asked.fetch_add(texts.len(), Ordering::SeqCst);
            }
            let mut vector = vec![0.; self.dims()];
            vector[0] = 1.;
            Ok(vec![vector; texts.len()])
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
        seat.put(&source("letter")).unwrap();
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
            body: Json(
                serde_json::to_string(&Claim {
                    kind: Kind::Reading,
                    holder: owner.agent().into(),
                    about: vec![owner.person().into()],
                    ..fact("Depot", "letter")
                })
                .unwrap(),
            ),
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
    let refs = [reference("letter")];
    let original = f.view.lines(&f.owner, &refs, 0).await.unwrap();
    assert_eq!(original.len(), 1);
    assert!(original[0].person);
    assert_eq!(f.follow().await, 2);
    assert_eq!(f.hits().await, 2);
    assert_eq!(f.follow().await, 0);
    assert_eq!(f.view.lines(&f.owner, &refs, 0).await.unwrap(), original);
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
    let mut lines: Vec<_> = (1..=255).map(|i| line(&format!("extra-{i}"), i)).collect();
    // The same speaker label can appear with and without a confirmed role.
    lines[0].person = true;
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
    let refs = [lines[0].source.clone(), lines[1].source.clone()];
    assert_eq!(f.view.lines(&f.owner, &refs, 0).await.unwrap(), lines[..2]);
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
        f.seat.withdraw("letter").unwrap();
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
async fn incompatible(f: Fixture, other: bool, wider: bool) {
    let known = other || wider;
    let old = line("old", 5);
    let key = Item::Said(old.source.clone());
    let query = || f.view.by_meaning(&f.owner, &[0., 1.], Scope::default(), 10);
    for background in [false, true] {
        f.view.clear(&f.owner).await.unwrap();
        if known {
            assert_eq!(
                f.view.bind_embedding(&f.owner, "test", 2).await.unwrap(),
                psys_cognition::mind::ports::EmbeddingSpace::Compatible
            );
        }
        assert!(
            f.view
                .supplement(
                    &f.owner,
                    Mark::default(),
                    std::slice::from_ref(&old),
                    &[(key.clone(), vec![0., 1.])]
                )
                .await
                .unwrap()
        );
        let original = query().await.unwrap();
        assert_eq!(original.len(), 1);
        let model = Arc::new(Model {
            other,
            wider,
            ..Model::default()
        });
        let worker = f.open(model.clone());
        if background {
            assert!(worker.follow(&f.owner, &Cancel::default()).await.is_err());
        } else {
            f.note(&worker).await;
        }
        assert_eq!(
            f.view
                .by_words(&f.owner, "Depot", Scope::default(), 10)
                .await
                .unwrap()
                .len(),
            2
        );
        let opening = OpeningIn {
            owner: f.owner.clone(),
            session: "opening".into(),
        };
        let cx = Cx {
            now: At(10),
            deadline: At(5000),
            utc_offset_min: None,
            cancel: Cancel::default(),
        };
        assert!(
            !worker
                .opening(&opening, &cx, 4096)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            worker.path_counts().embedding_mismatch,
            if background { 1 } else { 2 }
        );
        f.note(&f.open(model.clone())).await;
        assert_eq!(model.asked.load(Ordering::SeqCst), 0);
        assert_eq!(model.count.load(Ordering::SeqCst), 0);
        assert_eq!(query().await.unwrap(), original);
        assert_eq!(f.view.missing(&f.owner, None, 10).await.unwrap().len(), 2);
        if known {
            assert_eq!(f.follow().await, 2);
            f.note(&f.open(model.clone())).await;
            assert_eq!(f.follow().await, 0);
            let hits = query().await.unwrap();
            assert_eq!(hits.len(), 3);
            assert_eq!(hits[0], original[0]);
        }
    }
}
async fn renamed(f: Fixture) {
    incompatible(f, true, false).await
}
async fn resized(f: Fixture) {
    incompatible(f, false, true).await
}
async fn unidentified(f: Fixture) {
    incompatible(f, false, false).await
}
both!(renamed, memory_space_name, pg_space_name);
both!(resized, memory_space_dimension, pg_space_dimension);
both!(unidentified, memory_space_unknown, pg_space_unknown);

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn pg_space_failure_is_not_a_mismatch() {
    let db = pool();
    let f = Fixture::new(
        Arc::new(PgView::new(db.clone(), 2).await.unwrap()),
        "binding-failure",
    )
    .await;
    let model = Arc::new(Model::default());
    let worker = f.open(model.clone());
    db.close();
    let input = HeardIn {
        owner: f.owner.clone(),
        session: "new".into(),
        words: "Depot".into(),
    };
    let cx = Cx {
        now: At(1),
        deadline: At(5000),
        utc_offset_min: None,
        cancel: Cancel::default(),
    };
    assert!(Plug::<Heard>::at(&worker, &input, &cx).await.is_err());
    assert!(worker.follow(&f.owner, &cx.cancel).await.is_err());
    assert_eq!(worker.path_counts().embedding_mismatch, 0);
    assert_eq!(model.asked.load(Ordering::SeqCst), 0);
}
both!(rested, memory_skips_stored, pg_skips_stored);
both!(late, memory_late_reopens, pg_late_reopens);
both!(interrupted, memory_resumes, pg_resumes);
both!(paged, memory_partial_page, pg_partial_page);
both!(withdrawn, memory_withdraws, pg_withdraws);
both!(concurrent, memory_race, pg_race);

// The same cold start as the core. The projection is disposable, including
// its previous high-water marks and vectors. Only the seat and journal remain.
async fn rebuilt(f: Fixture) {
    assert_eq!(f.follow().await, 2);
    assert_eq!(f.hits().await, 2);
    f.seat.withdraw("record:1").unwrap();
    f.view.clear(&f.owner).await.unwrap();
    assert_eq!(f.hits().await, 0);

    // Reopen the durable seat and run the ordinary startup follower. The
    // original line is independent of the withdrawn claim it once supported.
    let model = Arc::new(Model::default());
    let engine = Engine::new(
        Arc::new(seat::Seat::open(&f.dir)),
        Arc::new(Journal),
        f.view.clone(),
        "test".into(),
    )
    .with_embed(model.clone());
    for _ in 0..2 {
        engine.follow(&f.owner, &Cancel::default()).await.unwrap();
        let hits = f
            .view
            .by_words(&f.owner, "Depot", Scope::default(), 10)
            .await
            .unwrap();
        let nearest = f
            .view
            .by_meaning(&f.owner, &[1., 0.], Scope::default(), 10)
            .await
            .unwrap();
        for result in [hits, nearest] {
            assert_eq!(result.len(), 1);
            assert_eq!(result[0].item, Item::Said(reference("letter")));
        }
        assert!(
            f.view
                .by_words(&f.owner, "common", Scope::default(), 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(model.count.load(Ordering::SeqCst), 1);
    }
}
both!(rebuilt, memory_rebuild_survivors, pg_rebuild_survivors);

/// The model on this computer. It needs no service and is never away.
#[derive(Default)]
struct Local(AtomicUsize);
impl Embed for Local {
    fn name(&self) -> &str {
        "local"
    }
    fn dims(&self) -> usize {
        384
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        Box::pin(async move {
            if purpose == Use::Stored {
                self.0.fetch_add(texts.len(), Ordering::SeqCst);
            }
            let mut vector = vec![0.; 384];
            vector[7] = 1.;
            Ok(vec![vector; texts.len()])
        })
    }
}

/// The main model. It fails at once or never answers while it is away.
#[derive(Default)]
struct Service {
    away: AtomicUsize,
    stored: AtomicUsize,
}
impl Embed for Service {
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
            match self.away.load(Ordering::SeqCst) {
                0 => {}
                2 if purpose == Use::Asked => std::future::pending().await,
                _ => return Err(PortError("away".into())),
            }
            if purpose == Use::Stored {
                self.stored.fetch_add(texts.len(), Ordering::SeqCst);
            }
            Ok(vec![vec![1., 0.]; texts.len()])
        })
    }
}

impl Fixture {
    /// Ask in words that no memory has. Only a vector can find one.
    async fn meant(&self, worker: &Engine, session: &str) -> bool {
        let input = HeardIn {
            owner: self.owner.clone(),
            session: session.into(),
            words: "Warehouse?".into(),
        };
        let cx = Cx {
            now: At(1),
            deadline: At(5000),
            utc_offset_min: None,
            cancel: Cancel::default(),
        };
        let notes = Plug::<Heard>::at(worker, &input, &cx).await.unwrap();
        notes.iter().any(|note| note.text.contains("Depot"))
    }
}

async fn stands_in(f: Fixture) {
    let service = Arc::new(Service::default());
    let local = Arc::new(Local::default());
    let with = |main: bool| {
        let (seat, view) = (f.seat.clone(), f.view.clone());
        let engine = Engine::new(seat, Arc::new(Journal), view, "test".into());
        let engine = engine.with_shadow(local.clone());
        if main {
            engine.with_embed(service.clone())
        } else {
            engine
        }
    };
    let counts = || {
        (
            service.stored.load(Ordering::SeqCst),
            local.0.load(Ordering::SeqCst),
        )
    };
    let none = Cancel::default();

    // Both fill on their own. While the service answers, only its index is used.
    let worker = with(true);
    let done = worker.follow(&f.owner, &none).await.unwrap();
    assert_eq!((done.missing_vectors, done.missing_shadow), (0, 0));
    assert_eq!(counts(), (2, 2));
    assert!(f.meant(&worker, "well").await);
    assert_eq!(worker.path_counts().shadow_searches, 0);

    // An error and a hang, both of which the next question may meet first.
    for (away, late) in [(1, 0), (2, 1)] {
        service.away.store(away, Ordering::SeqCst);
        let worker = with(true);
        assert!(f.meant(&worker, &format!("away-{away}")).await);
        let counts = worker.path_counts();
        assert_eq!(counts.shadow_searches, 1);
        assert_eq!((counts.embed_late, counts.embed_failed), (late, 1 - late));
    }
    // Without a key there is no main model at all.
    let keyless = with(false);
    assert!(f.meant(&keyless, "keyless").await);
    assert_eq!(f.hits().await, 2);

    // What arrives meanwhile goes to the shadow, and to the main index later.
    let mark = f.view.mark(&f.owner).await.unwrap();
    let extra = [line("extra", 9)];
    assert!(
        f.view
            .supplement(&f.owner, mark, &extra, &[])
            .await
            .unwrap()
    );
    let worker = with(true);
    let done = worker.follow(&f.owner, &none).await.unwrap();
    assert_eq!((done.missing_vectors, done.missing_shadow), (1, 0));
    assert_eq!(counts(), (2, 3));
    service.away.store(0, Ordering::SeqCst);
    let done = worker.follow(&f.owner, &none).await.unwrap();
    assert_eq!((done.missing_vectors, done.missing_shadow), (0, 0));
    assert_eq!(counts(), (3, 3));
    assert_eq!(f.hits().await, 3);
    assert!(f.meant(&worker, "back").await);
    assert_eq!(worker.path_counts().shadow_searches, 0);

    // A withdrawn memory is in neither index, whichever one answers.
    f.seat.withdraw("letter").unwrap();
    service.away.store(1, Ordering::SeqCst);
    for (worker, session) in [(with(true), "gone"), (with(false), "gone-keyless")] {
        assert!(!f.meant(&worker, session).await);
        worker.follow(&f.owner, &none).await.unwrap();
        assert!(!f.meant(&worker, session).await);
    }
    let mut asked = vec![0.; 384];
    asked[7] = 1.;
    let left = f.view.by_shadow(&f.owner, &asked, Scope::default(), 9);
    let left: Vec<_> = left
        .await
        .unwrap()
        .into_iter()
        .map(|hit| hit.item)
        .collect();
    assert_eq!(left, [Item::Said(reference("extra"))]);
}
both!(stands_in, memory_shadow, pg_shadow);
