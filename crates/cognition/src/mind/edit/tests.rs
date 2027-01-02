// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    claim::{Relation, Standing, Verdict},
    engine::Engine,
    period::Period,
    recall::{MemoryView, trace},
};
use psys_outlets::commit::RecordReader;
use psys_outlets::{
    BoxFuture, Cancel,
    past::{Line, Stretch},
    run::{Todo, Worker},
    seat_test::block,
};
use std::{panic, path::PathBuf};

mod authority;
mod opening;
mod race;
mod readers;
mod redraw;
mod restart;
mod speaking;

mod seat {
    include!("../../moirai/seat.rs");
}

mod crash {
    pub struct Interrupted;

    pub fn pause(dir: &std::path::Path) -> ! {
        super::restart::pause(dir);
        std::panic::resume_unwind(Box::new(Interrupted))
    }
}

fn owner() -> Owner {
    Owner::new("app", "Ada", "agent").unwrap()
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

struct Journal(Stretch);

impl Journal {
    fn new(id: &str, text: &str) -> Self {
        Self(Stretch {
            source: source(&format!("edit/%{id}")),
            session: "edits".into(),
            lines: vec![Line {
                of: None,
                utc_offset_min: None,
                source: source(id),
                at: At(20),
                what: What::Said {
                    by: By::Person,
                    text: text.into(),
                },
            }],
        })
    }

    fn edit(&self, seq: u64, seen: u64) -> Correction<'_> {
        Correction {
            seq,
            seen,
            stretch: &self.0.source,
            held: Some(Span {
                from: Some(Moment(-10)),
                to: None,
            }),
            now: At(30),
        }
    }
}

impl Past for Journal {
    fn ended<'a>(&'a self, who: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async move {
            assert_eq!(who, &owner());
            Ok(vec![(self.0.source.clone(), At(20))])
        })
    }

    fn stretch<'a>(
        &'a self,
        who: &'a Owner,
        id: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(
            async move { Ok((who == &owner() && id == &self.0.source).then(|| self.0.clone())) },
        )
    }
}

// Publish a correction to the background worker only after the editor commits it.
#[derive(Default)]
struct Published(std::sync::Mutex<Vec<Stretch>>);

impl Published {
    fn push(&self, journal: &Journal) {
        self.0.lock().unwrap().push(journal.0.clone());
    }
}

impl Past for Published {
    fn ended<'a>(&'a self, who: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async move {
            assert_eq!(who, &owner());
            Ok(self
                .0
                .lock()
                .unwrap()
                .iter()
                .map(|s| (s.source.clone(), At(20)))
                .collect())
        })
    }

    fn stretch<'a>(
        &'a self,
        who: &'a Owner,
        id: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move {
            assert_eq!(who, &owner());
            Ok(self
                .0
                .lock()
                .unwrap()
                .iter()
                .find(|s| s.source == *id)
                .cloned())
        })
    }
}

struct Fixture {
    dir: PathBuf,
    seat: Arc<seat::Seat>,
    edits: Edits,
    journal: Journal,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).unwrap();
    }
}

fn write(seat: &dyn Commit, key: &str, proposals: Vec<Proposal>) {
    let step = Step {
        engine: NAME.into(),
        owner: owner(),
        key: StepKey(key.into()),
        basis: vec![],
        seen: None,
    };
    let Claimed::Yours(lease) = block(seat.claim(step, At(1), 100, 3)).unwrap() else {
        panic!()
    };
    assert!(matches!(
        block(seat.commit(lease, proposals)).unwrap(),
        Committed::Written(_)
    ));
}

fn reading(f: &Fixture) -> Proposal {
    let mut c = f.list().claims.remove(0).claim;
    c.kind = Kind::Reading;
    c.about = vec!["Ada".into()];
    c.text = "Ada enjoys living in Oslo".into();
    c.holder = owner().agent().into();
    c.derived_from = vec![Ref::from(&record(1))];
    c.evidence.clear();
    Proposal {
        kind: kind::CLAIM.into(),
        body: Json(serde_json::to_string(&c).unwrap()),
        at: At(5),
        made_from: c.rests_on(),
    }
}

fn setup(kind: Kind) -> Fixture {
    setup_with(kind, |_| {})
}

fn setup_with(kind: Kind, configure: impl FnOnce(&mut Claim)) -> Fixture {
    let dir = std::env::temp_dir().join(format!("edit-{}", uuid::Uuid::new_v4()));
    let seat = Arc::new(seat::Seat::open(&dir));
    block(seat.start(NAME)).unwrap();
    seat.put(&source("first")).unwrap();
    let mut original = Claim {
        confidence: None,
        other: false,
        visibility: Default::default(),
        layer: Default::default(),
        revision_state: None,
        kind,
        holder: "Ada".into(),
        origin: None,
        text: "Oslo".into(),
        relation: Some(Relation {
            subject: "Ada".into(),
            predicate: "home".into(),
            object: "Oslo".into(),
        }),
        about: vec!["Oslo".into()],
        held: Span::default(),
        said_at: Some(Moment(1)),
        utc_offset_min: Some(540),
        held_utc_offset_min: None,
        learned_at: Moment(2),
        fiction: false,
        evidence: vec![Quote {
            line: Ref::from(&source("first")),
            start: 0,
            end: 4,
        }],
        derived_from: vec![],
        replaces: None,
    };
    configure(&mut original);
    write(
        &*seat,
        "form/1/edit%2F%25first/1/0",
        vec![Proposal {
            kind: kind::CLAIM.into(),
            at: At(2),
            body: Json(serde_json::to_string(&original).unwrap()),
            made_from: original.rests_on(),
        }],
    );
    Fixture {
        dir,
        edits: Edits(seat.clone()),
        seat,
        journal: Journal::new("second", "서울"),
    }
}

impl Fixture {
    fn correct(&self) -> Result<u64, Error> {
        block(
            self.edits
                .correct(&owner(), &self.journal, self.journal.edit(1, 1)),
        )
    }

    fn list(&self) -> Listing {
        let (_, view) = self.follow();
        block(self.edits.list(&owner(), &*view, 0)).unwrap()
    }

    fn follow(&self) -> (Engine, Arc<MemoryView>) {
        let view = Arc::new(MemoryView::default());
        let engine = Engine::new(
            self.seat.clone(),
            Arc::new(Journal(self.journal.0.clone())),
            view.clone(),
            "test".into(),
        );
        block(engine.follow(&owner(), &Cancel::default())).unwrap();
        (engine, view)
    }

    fn receipts(&self) -> Vec<(u64, StepKey)> {
        block(self.seat.done(NAME, &owner(), 0, 100)).unwrap()
    }
}

#[test]
fn keeps_history_but_only_the_correction_is_current() {
    let f = setup(Kind::Fact);
    assert_eq!(f.correct(), Ok(2));
    let listing = f.list();
    let [old, new] = listing.claims.as_slice() else {
        panic!()
    };
    assert_eq!(old.claim.text, "Oslo");
    assert_eq!(old.replaced_by, Some(2));
    assert_eq!(new.replaced_by, None);
}

#[test]
fn corrections_preserve_private_access_without_inheriting_approval() {
    for (visibility, holder) in [(Visibility::Private, "Ben"), (Visibility::Shared, "Ada")] {
        let f = setup_with(Kind::Fact, |claim| {
            claim.visibility = visibility;
            claim.holder = "Ben".into();
            claim.other = true;
            claim.revision_state = Some(RevisionState::Approved);
        });
        assert_eq!(f.correct(), Ok(2));
        let (_, view) = f.follow();
        let listing = block(f.edits.list(&owner(), &*view, 0)).unwrap();
        let [old, new] = listing.claims.as_slice() else {
            panic!()
        };
        assert_eq!(old.claim.revision_state, Some(RevisionState::Approved));
        assert_eq!(new.claim.revision_state, Some(RevisionState::Edited));
        assert_eq!(new.claim.visibility, visibility);
        assert_eq!(new.claim.holder, holder);
        // Ben may have the name of the agent. Ada made the shared one.
        assert_eq!(new.claim.other, visibility == Visibility::Private);
        assert!(new.claim.visible_to("Ben"));
        assert_eq!(
            new.claim.visible_to("Ada"),
            visibility == Visibility::Shared
        );
        let hits = block(view.by_words(&owner(), "서울", Default::default(), 10)).unwrap();
        assert_eq!(hits.is_empty(), visibility == Visibility::Private);
    }
}

#[test]
fn an_edit_keeps_its_own_calendar_and_an_inherited_interval_keeps_its_old_one() {
    let day = Span {
        from: Some(Moment(0)),
        to: Some(Moment(86_400_000)),
    };
    for (held, old, inherit, interval) in [
        (day, None, true, Some(0)),
        (day, Some(-210), true, Some(-210)),
        // The same calendar needs no second offset.
        (day, Some(540), true, None),
        // There is no interval to inherit.
        (Span::default(), None, true, None),
        (day, None, false, None),
    ] {
        let mut f = setup_with(Kind::Fact, |claim| {
            claim.held = held;
            claim.utc_offset_min = old;
        });
        f.journal.0.lines[0].utc_offset_min = Some(540);
        let mut edit = f.journal.edit(1, 1);
        if inherit {
            edit.held = None;
        }
        assert_eq!(block(f.edits.correct(&owner(), &f.journal, edit)), Ok(2));
        let new = &f.list().claims[1].claim;
        assert_eq!(new.utc_offset_min, Some(540));
        assert_eq!(new.held_utc_offset_min, interval, "{held:?} {old:?}");
    }
}

#[test]
fn only_the_verdict_depends_on_both_claims() {
    let f = setup(Kind::Fact);
    assert_eq!(f.correct(), Ok(2));
    let listing = f.list();
    let new = &listing.claims[1];
    assert_eq!(new.claim.text, "서울");
    assert!(new.claim.about.is_empty());
    assert_eq!(new.claim.held.from, Some(Moment(-10)));
    assert_eq!(new.claim.said_at, Some(Moment(20)));
    assert_eq!(new.claim.learned_at, Moment(30));
    assert_eq!(
        new.claim.evidence,
        [Quote {
            line: Ref::from(&source("second")),
            start: 0,
            end: 6
        }]
    );
    assert_eq!(listing.through, 4);
    assert_eq!(new.claim.replaces, None);
    assert_eq!(new.claim.rests_on(), [source("second")]);
    let rows = block(f.seat.read(NAME, &owner(), 1, 10)).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].proposal.kind, kind::CLAIM);
    assert_eq!(rows[0].proposal.made_from, [source("second")]);
    assert_ne!(rows[0].key, rows[1].key);
    assert_eq!(rows[1].proposal.kind, kind::VERDICT);
    assert_eq!(rows[1].proposal.made_from, [record(1), record(2)]);
    assert_eq!(rows[2].key, rows[1].key);
    assert_eq!(rows[2].proposal.kind, "mind_link");
    assert!(rows[2].proposal.made_from.is_empty());
    assert_eq!(rows[2].proposal.at, At(0));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&rows[2].proposal.body.0).unwrap(),
        serde_json::json!({"earlier":1,"later":2,"reason":"corrected"})
    );
    let v: Verdict = serde_json::from_str(&rows[1].proposal.body.0).unwrap();
    assert_eq!(v.earlier, Ref::from(&record(1)));
    assert_eq!(v.later, Ref::from(&record(2)));
    assert_eq!(v.standing, Standing::Replaces(Why::Corrected));
}

#[test]
fn retry_after_interruption_on_either_side_of_publish_has_one_receipt_per_step() {
    for published in [false, true] {
        let f = setup(Kind::Fact);
        let mut writer = seat::Seat::open(&f.dir);
        if published {
            writer.pause_after_commit = true;
        } else {
            writer.pause_before_publish();
        }
        let crash = panic::catch_unwind(|| {
            block(Edits(Arc::new(writer)).correct(&owner(), &f.journal, f.journal.edit(1, 1)))
        });
        assert!(crash.unwrap_err().is::<crash::Interrupted>());
        assert_eq!(f.list().claims.len(), if published { 2 } else { 1 });
        let reopened = Edits(Arc::new(seat::Seat::open(&f.dir)));
        let mut retry = f.journal.edit(1, 1);
        retry.now = At(60_000);
        assert_eq!(block(reopened.correct(&owner(), &f.journal, retry)), Ok(2));
        assert_eq!(f.correct(), Ok(2));
        assert_eq!(f.receipts().len(), 3);
        assert_eq!(f.list().through, 4);
    }
}

#[test]
fn stale_screens_cannot_write_even_after_an_empty_step() {
    let f = setup(Kind::Fact);
    write(&*f.seat, "advance", vec![]);
    assert_eq!(f.correct(), Err(Error::Changed));
    assert_eq!(f.receipts().len(), 2);
    f.seat.withdraw("first").unwrap();
    assert_eq!(f.correct(), Err(Error::Unavailable));
    assert_eq!(f.receipts().len(), 2);
    assert!(f.list().claims.is_empty());
}

#[test]
fn refuses_another_edit_of_the_original_and_mismatched_replays() {
    let f = setup(Kind::Fact);
    f.correct().unwrap();
    let other = Journal::new("third", "Paris");
    assert_eq!(
        block(f.edits.correct(&owner(), &other, other.edit(1, 4))),
        Err(Error::Replaced)
    );
    let mut edit = f.journal.edit(1, 1);
    edit.held = None;
    assert_eq!(
        block(f.edits.correct(&owner(), &f.journal, edit)),
        Err(Error::Conflict)
    );
    assert_eq!(f.receipts().len(), 3);
    assert_eq!(f.list().through, 4);
}

#[test]
fn thoughts_require_editing_their_sources() {
    for kind in [Kind::Reading, Kind::Page] {
        let f = setup(kind);
        assert_eq!(f.correct(), Err(Error::Thought));
        assert_eq!(f.receipts().len(), 1);
        assert_eq!(f.list().through, 1);
    }
}

#[test]
fn withdrawing_each_correction_restores_its_predecessor() {
    let f = setup(Kind::Opinion);
    let second = f.correct().unwrap();
    let third = Journal::new("third", "Paris");
    assert_eq!(
        block(f.edits.correct(&owner(), &third, third.edit(second, 4))),
        Ok(5)
    );
    let current = || {
        f.list()
            .claims
            .into_iter()
            .filter(|k| k.replaced_by.is_none())
            .map(|k| k.claim.text)
            .collect::<Vec<_>>()
    };
    let latest = current();
    let (_, view) = f.follow();
    let links = block(view.verdicts(&owner(), &[5])).unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].1.earlier, Ref::from(&record(2)));
    assert_eq!(links[0].1.later, Ref::from(&record(5)));
    f.seat.withdraw("third").unwrap();
    let previous = current();
    f.seat.withdraw("second").unwrap();
    assert_eq!(current(), ["Oslo"]);
    assert_eq!(f.list().claims.len(), 1);
    assert_eq!(f.receipts().len(), 5);
    assert_eq!(latest, ["Paris"]);
    assert_eq!(previous, ["서울"]);
}

#[test]
fn forgetting_the_original_keeps_the_independent_correction() {
    let f = setup(Kind::Fact);
    f.correct().unwrap();
    f.seat.withdraw("first").unwrap();
    let listing = f.list();
    assert_eq!(listing.claims.len(), 1);
    assert_eq!(listing.claims[0].claim.text, "서울");
}

#[test]
fn owner_and_person_must_match_the_recorded_sources() {
    let mut f = setup(Kind::Fact);
    let stranger = Owner::new("app", "Ben", "agent").unwrap();
    assert!(
        block(f.edits.list(&stranger, &MemoryView::default(), 0))
            .unwrap()
            .claims
            .is_empty()
    );
    let foreign = Journal::new("foreign", "Lima");
    let mut local = f.journal.edit(1, 1);
    local.stretch = &foreign.0.source;
    assert_eq!(
        block(f.edits.correct(&owner(), &f.journal, local)),
        Err(Error::Unavailable)
    );
    assert_eq!(
        block(f.edits.correct(&stranger, &f.journal, f.journal.edit(1, 1))),
        Err(Error::Unavailable)
    );
    assert!(
        block(f.seat.done(NAME, &stranger, 0, 1))
            .unwrap()
            .is_empty()
    );
    f.journal.0.lines[0].what = What::Said {
        by: By::Agent,
        text: "Paris".into(),
    };
    assert_eq!(f.correct(), Err(Error::InvalidLine));
    assert_eq!(f.receipts().len(), 1);
}

#[test]
fn background_reads_the_line_but_neither_extracts_nor_rejudges_it() {
    let f = setup(Kind::Fact);
    f.correct().unwrap();
    let view = Arc::new(MemoryView::default());
    let engine = Engine::new(
        f.seat.clone(),
        Arc::new(Journal(f.journal.0.clone())),
        view.clone(),
        "test".into(),
    )
    .with_thought(Arc::new(Period));
    for _ in 0..5 {
        match block(engine.next(&owner(), At(50))).unwrap() {
            Some(Todo::Ask(..)) => panic!("unexpected model request"),
            Some(Todo::Ready(step, proposals)) => write(&*f.seat, &step.key.0, proposals),
            None => {
                let history = block(trace(&*view, &owner(), 2)).unwrap();
                assert_eq!(history.lines[0].text, "서울");
                assert_eq!(history.versions.len(), 2);
                assert_eq!(history.versions[0].replaced_by, Some(2));
                assert_eq!(f.list().claims.len(), 2);
                let links = block(view.verdicts(&owner(), &[1, 2])).unwrap();
                assert_eq!(links.len(), 1);
                assert_eq!(links[0].1.standing, Standing::Replaces(Why::Corrected));
                assert_eq!(history.versions[1].claim.replaces, None);
                return;
            }
        }
    }
    panic!("background did not settle");
}
