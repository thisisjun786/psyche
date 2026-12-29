// SPDX-License-Identifier: AGPL-3.0-only
use psyche_behavior::{Behavior, Context, Definition};
use psyche_cognition::moirai::{Recall, Remember};
use psyche_outlets::{
    At, Cancel, Json, Owner,
    commit::Commit,
    model::Instructions,
    outlets::*,
    past::{By, Line, What},
};
use psyche_runtime::{
    drive::seat::FileSeat,
    host::dispatch::{Dispatcher, plug_test::check},
};
use serde_json::json;
use std::sync::Arc;
use tide_note::{Harbor, Tide};

const DESK: Definition<'static> = Definition {
    product: "Harbor Desk",
    rules: "",
    name: "Guide",
    voice: "Short sentences.",
    duties: "Explain departures.",
    method: "Say when unsure.",
    needs: &[],
};

fn owner() -> Owner {
    Owner::new("trial", "person", "guide").unwrap()
}

fn opening() -> OpeningIn {
    OpeningIn {
        owner: owner(),
        session: "walk".into(),
    }
}

fn heard() -> HeardIn {
    HeardIn {
        owner: owner(),
        session: "walk".into(),
        words: "coastal".into(),
    }
}

fn note(text: &str) -> Note {
    Note {
        text: text.into(),
        seen: Seen::ModelOnly,
        from: vec![],
    }
}

fn context() -> Box<dyn Plug<Heard>> {
    Box::new(Context::new(owner(), |_, _| Ok(vec![note("Saturday.")])))
}

#[tokio::test]
async fn pieria() {
    let expected = Instructions {
        fixed: DESK.compile(&[]).unwrap(),
        session: String::new(),
    };
    assert!(
        expected
            .fixed
            .contains("You are Guide, a Harbor Desk agent.")
    );
    check::<Instructing>(
        Box::new(Behavior::new(owner(), DESK, &[]).unwrap()),
        opening(),
        expected,
    )
    .await;
    check::<Heard>(context(), heard(), vec![note("Saturday.")]).await;
}

#[tokio::test]
async fn outside() {
    check::<Heard>(
        Box::new(Tide("14:20")),
        heard(),
        vec![note("High tide at 14:20.")],
    )
    .await;
    let act = |outward| ActIn {
        owner: owner(),
        session: "walk".into(),
        tool: "send".into(),
        args: Json("{}".into()),
        outward,
    };
    check::<ActBefore>(
        Box::new(Harbor),
        act(true),
        Narrow::Ask("Leaves the harbor.".into()),
    )
    .await;
    check::<ActBefore>(Box::new(Harbor), act(false), Narrow::NoObjection).await;
}

#[tokio::test]
async fn moirai_and_combined_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seat");
    let quote = "I prefer coastal trails";
    let line = Line {
        utc_offset_min: None,
        of: None,
        source: SourceRef {
            id: "person-line".into(),
            revision: 1,
        },
        at: At(0),
        what: What::Said {
            by: By::Person,
            text: quote.into(),
        },
    };
    let seat = Arc::new(FileSeat::open(&path).unwrap());
    seat.start("moirai").await.unwrap();
    Remember::new(seat)
        .keep(&owner(), &line, quote, At(1))
        .await
        .unwrap();
    let seat = Arc::new(FileSeat::open(&path).unwrap());
    let recall = || Box::new(Recall::new(seat.clone()));
    let memory = Note {
        seen: Seen::ModelOnly,
        from: vec![
            line.source,
            SourceRef {
                id: "record:1".into(),
                revision: 1,
            },
        ],
        text: json!({
            "kind":"moirai",
            "facts":[{"date":"1970-01-01","message":"person-line","quote":quote,
                "text":quote,"standing":true,"start":0,"end":quote.len()}],
            "ids":[[1,0]]
        })
        .to_string(),
    };
    check::<Opening>(recall(), opening(), vec![memory.clone()]).await;
    check::<Heard>(recall(), heard(), vec![memory.clone()]).await;
    check::<Ended>(
        recall(),
        EndedIn {
            owner: owner(),
            session: Some("walk".into()),
            label: "chat".into(),
        },
        Look::Soon,
    )
    .await;

    let mut plugs = Plugs {
        instructing: vec![Box::new(Behavior::new(owner(), DESK, &[]).unwrap())],
        opening: vec![recall()],
        heard: vec![context(), recall(), Box::new(Tide("14:20"))],
        act_before: vec![Box::new(Harbor)],
        ended: vec![recall()],
        ..Default::default()
    };
    psyche_cognition::moirai::require(&mut plugs);
    let dispatcher = Dispatcher::new(plugs).unwrap();
    let report = dispatcher.heard(heard(), &Cancel::default()).await;
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(
        report.value,
        [
            ("behavior.context".into(), note("Saturday.")),
            ("moirai.heard".into(), memory),
            ("tide".into(), note("High tide at 14:20.")),
        ]
    );
}
