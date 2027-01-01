// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::index::owner;
use psys_cognition::moirai::{Moirai, Remember};
use psys_outlets::{
    BoxFuture,
    commit::{Claimed, Commit, Committed, Proposal, RecordReader, Refusal, Step, StepKey},
    past::{By, Line, Past, Stretch, What},
    run::{Asked, Todo, Worker},
};
use psys_types::{At, Json, Owner, SourceRef};
use serde_json::{Value, json};
use std::sync::Arc;

async fn write(seat: &dyn Commit, step: Step, proposals: Vec<Proposal>) -> Committed {
    let Claimed::Yours(claim) = seat.claim(step, At(1), 100, 3).await.unwrap() else {
        panic!("expected a fresh claim");
    };
    seat.commit(claim, proposals).await.unwrap()
}

pub(super) async fn propose(seat: &dyn Commit, engine: &str, kinds: &[&str]) -> Committed {
    seat.start(engine).await.unwrap();
    let step = Step {
        engine: engine.into(),
        owner: owner(),
        key: StepKey(kinds.join("/")),
        basis: vec![],
        seen: None,
    };
    let proposals = kinds
        .iter()
        .map(|&kind| Proposal {
            kind: kind.into(),
            at: At(1),
            body: Json("{}".into()),
            made_from: vec![],
        })
        .collect();
    write(seat, step, proposals).await
}

async fn rejected(engine: &str, kinds: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seat");
    let seat = open(path.clone()).unwrap();
    assert_eq!(
        propose(&seat, engine, kinds).await,
        Committed::Refused(Refusal::NotAllowed),
        "{engine} proposed {kinds:?}"
    );
    let reopened = open(path).unwrap();
    assert!(
        reopened
            .read(engine, &owner(), 0, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        reopened
            .done(engine, &owner(), 0, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn world_cannot_write_a_task() {
    rejected("world", &["task"]).await;
}

#[tokio::test]
async fn one_task_refuses_the_whole_world_batch() {
    rejected("world", &["world_open", "task", "life_event"]).await;
}

#[tokio::test]
async fn kinds_belong_to_their_engine_and_legacy_names_are_exact() {
    for (engine, kind) in [
        ("world", "memory"),
        ("world", "mind_event"),
        ("world", "worldwide"),
        ("world", "lifetime"),
        ("moirai", "world_day"),
        ("moirai", "life_event"),
        ("moirai", "mindful"),
        ("moirai", "memory_extra"),
        ("pieria", "memory"),
        ("moirai", "pieria_rule"),
        ("space/advisory", "world_open"),
        ("space/advisory", "task"),
        ("world", "space_advice"),
        ("other", "world_open"),
        ("other", "mind_event"),
        ("other", "draft"),
        ("pieria", "clotho_space_opened"),
        ("world", "lachesis_shift"),
        ("moirai", "lachesis_rule"),
        ("space/harbor", "clotho_space_event"),
    ] {
        rejected(engine, &[kind]).await;
    }
}

#[tokio::test]
async fn each_engine_can_persist_its_own_kinds() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seat");
    let seat = open(path.clone()).unwrap();
    let world = [
        "world_open",
        "world_absent",
        "world_event",
        "world_views",
        "world_day",
        "world_day_close",
        "world_skipped",
        "world_gap",
        "world_give_up",
        "life_event",
    ];
    let moirai = [
        "memory",
        "draft",
        "give_up",
        "selection",
        "replace",
        "mind_event",
    ];
    let pieria = ["pieria_correction", "pieria_contact"];
    for (engine, kinds) in [
        ("world", world.as_slice()),
        ("space/advisory", &["space_made", "space_advice"]),
        ("moirai", moirai.as_slice()),
        ("pieria", pieria.as_slice()),
    ] {
        assert!(matches!(
            propose(&seat, engine, kinds).await,
            Committed::Written(_)
        ));
        let rows = open(path.clone())
            .unwrap()
            .read(engine, &owner(), 0, 20)
            .await
            .unwrap();
        assert_eq!(
            rows.iter()
                .map(|r| r.proposal.kind.as_str())
                .collect::<Vec<_>>(),
            kinds
        );
    }
}

#[tokio::test]
async fn a_declared_space_can_be_opened_and_lived_in() {
    use psys_outlets::{canon, stream::Scope};
    let dir = tempfile::tempdir().unwrap();
    let seat = open(dir.path().join("seat")).unwrap();
    let space = |id| {
        let owner = Scope::Space { space: id }.owner("psyche", "local");
        owner.unwrap()
    };
    let write_to = async |engine: &str, owner: Owner, proposal: Proposal| {
        seat.start(engine).await.unwrap();
        let step = Step {
            engine: engine.into(),
            owner,
            key: StepKey(proposal.kind.clone()),
            basis: vec![],
            seen: None,
        };
        write(&seat, step, vec![proposal]).await
    };
    let opened = canon::Event::SpaceOpened(canon::SpaceOpened {
        reality: canon::Reality::Real,
        withdrawal: canon::Withdrawal::RemoveDerived,
    });
    let change = || Proposal {
        kind: "space_change".into(),
        at: At(2),
        body: Json(r#"{"v":1,"space":"harbor","reality":"real"}"#.into()),
        made_from: vec![],
    };
    let done = write_to("clotho", space("harbor"), opened.proposal(At(1))).await;
    assert!(matches!(done, Committed::Written(_)));
    let done = write_to("space/harbor", space("harbor"), change()).await;
    assert!(matches!(done, Committed::Written(_)));
    // No space writes into another one.
    let done = write_to("space/attic", space("harbor"), change()).await;
    assert_eq!(done, Committed::Refused(Refusal::NotAllowed));
}

#[tokio::test]
async fn old_foreign_records_remain_readable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seat");
    let old = FileSeat::open(&path).unwrap();
    assert_eq!(
        propose(&old, "world", &["task"]).await,
        Committed::Written(vec![1])
    );
    drop(old);
    let seat = open(path).unwrap();
    let rows = seat.read("world", &owner(), 0, 10).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].proposal.kind, "task");
}

struct History(Stretch);

impl Past for History {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async move { Ok(vec![(self.0.source.clone(), At(1))]) })
    }

    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move { Ok((&self.0.source == source).then(|| self.0.clone())) })
    }
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

#[tokio::test]
async fn moirai_can_select_publish_and_replace_a_memory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seat");
    let seat = Arc::new(open(path.clone()).unwrap());
    seat.start("moirai").await.unwrap();
    let owner = owner();
    let said = |id, text: &str| Line {
        utc_offset_min: None,
        source: source(id),
        of: None,
        at: At(1),
        what: What::Said {
            by: By::Person,
            text: text.into(),
        },
    };
    let original = said("first", "The ferry leaves Monday.");
    Remember::new(seat.clone())
        .keep(&owner, &original, "Monday", At(1))
        .await
        .unwrap();
    let prior = seat.read("moirai", &owner, 0, 1).await.unwrap();
    let body: Value = serde_json::from_str(&prior[0].proposal.body.0).unwrap();
    let note = Line {
        utc_offset_min: None,
        source: source("note"),
        of: None,
        at: At(1),
        what: What::Noted {
            plug: "moirai.heard".into(),
            text: json!({"kind":"moirai", "ids":[[1,0]], "facts":body["facts"]}).to_string(),
            from: vec![original.source],
        },
    };
    let text = "The ferry leaves Tuesday.";
    let history = History(Stretch {
        source: source("trip"),
        session: "trip".into(),
        lines: vec![note, said("update", text)],
    });
    let worker =
        Moirai::new(seat.clone(), "model".into(), "low".into()).with_past(Arc::new(history));
    let fact = json!({"message":"update","date":"1970-01-01","text":text,
        "quote":text,"standing":false,"replaces":[1,0]});
    for answer in [json!({"facts":[fact]}), json!({"keep":[0]})] {
        let Some(Todo::Ask(step, runs)) = worker.next(&owner, At(1)).await.unwrap() else {
            panic!("expected draw or verification");
        };
        let proposals = worker
            .read(
                &step,
                &[Asked {
                    run: &runs.first,
                    answer: &Json(answer.to_string()),
                }],
            )
            .unwrap();
        assert!(matches!(
            write(seat.as_ref(), step, proposals).await,
            Committed::Written(_)
        ));
    }
    for _ in 0..2 {
        let Some(Todo::Ready(step, proposals)) = worker.next(&owner, At(1)).await.unwrap() else {
            panic!("expected publication or replacement");
        };
        assert!(matches!(
            write(seat.as_ref(), step, proposals).await,
            Committed::Written(_)
        ));
    }
    let rows = open(path)
        .unwrap()
        .read("moirai", &owner, 0, 10)
        .await
        .unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| r.proposal.kind.as_str())
            .collect::<Vec<_>>(),
        ["memory", "draft", "selection", "memory", "replace"]
    );
    assert!(rows[3].proposal.body.0.contains(text));
    assert_eq!(rows[4].key.0, "replace/first/17-23/update");
}
