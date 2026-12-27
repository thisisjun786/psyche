// SPDX-License-Identifier: MIT
use super::*;
use psyche_cognition::mind::{
    authority::Role,
    engine::{
        Engine, NAME,
        peer::{Audience, Dreamer, Experience, Target},
    },
};
use psyche_outlets::{
    At, BoxFuture, Json,
    commit::{Claimed, Commit, Committed, Unsure},
    outlets::SourceRef,
    past::{By, Line, Past, Stretch, What},
    run::{Asked, Todo, Worker},
};
use serde_json::json;
use std::sync::Arc;

struct PastTea;
const WORDS: [&str; 2] = ["I enjoy tea for the scent.", "I love tea for the warmth."];

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}
impl Past for PastTea {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async { Ok(vec![(source("tea"), At(2))]) })
    }
    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        id: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move {
            Ok(Some(Stretch {
                source: id.clone(),
                session: "break".into(),
                lines: WORDS
                    .iter()
                    .enumerate()
                    .map(|(i, text)| Line {
                        source: source(&format!("cup{i}")),
                        at: At(1),
                        utc_offset_min: None,
                        of: None,
                        what: What::Said {
                            by: By::Person,
                            text: text.to_string(),
                        },
                    })
                    .collect(),
            }))
        })
    }
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn private_patterns_recheck_the_live_seat_before_serving_an_old_projection() {
    let owner = Owner::new("p", "guest", "agent").unwrap();
    let dir = std::env::temp_dir().join(format!("tea-seat-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let seat = Arc::new(recovery::seat::Seat::open(&dir));
    seat.start(NAME).await.unwrap();
    let mut policy = Dreamer::new(owner.clone(), At(10));
    policy.sessions.insert("break".into(), true);
    for (i, text) in WORDS.iter().enumerate() {
        policy.experiences.insert(
            reference(&format!("cup{i}")),
            Experience {
                id: format!("break-{i}"),
                target: Target::Person,
                reason: 0..text.len(),
            },
        );
    }
    let open = |view| {
        Engine::new(seat.clone(), Arc::new(PastTea), view, "fixture".into())
            .with_dreamer(policy.clone())
    };
    let view = Arc::new(PgView::new(pool(), 2).await.unwrap());
    view.clear(&owner).await.unwrap();
    let worker = open(view.clone());
    let writer = Role::Past.writer(seat.as_ref(), &owner);
    let claims: Vec<_> = WORDS
        .iter()
        .enumerate()
        .map(|(i, text)| {
            json!({
                "line":i+1,"quote":text,"text":text,"kind":"fact","holder":"guest"
            })
        })
        .collect();
    for label in [
        "form_draw",
        "moirai_deduce",
        "moirai_deduce",
        "moirai_induce",
    ] {
        let Some(Todo::Ask(step, runs)) = worker.next(&owner, At(10)).await.unwrap() else {
            panic!()
        };
        assert_eq!(runs.first.label, label);
        let Claimed::Yours(lease) = writer.claim(step.clone(), At(10), 100, 3).await.unwrap()
        else {
            panic!()
        };
        let answer = match label {
            "form_draw" => json!({"claims":claims}),
            "moirai_deduce" => {
                json!({"observations":[{"kind":"taste","topic":"tea","text":"Enjoyed this cup."}]})
            }
            _ => json!({"patterns":[{"text":"Savouring afternoon tea.","confidence":"medium"}]}),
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
            writer.commit(lease, proposals).await.unwrap(),
            Committed::Written(_)
        ));
    }
    let cards = worker
        .peer_cards(&owner, Audience::Answer, Moment(10))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cards.person.entries.len(), 1);
    assert_eq!(cards.person.entries[0].1.evidence.len(), 2);
    assert!(
        view.by_words(&owner, "Savouring", Scope::default(), 5)
            .await
            .unwrap()
            .is_empty()
    );
    // Leave the PostgreSQL snapshot at the old position while the seat advances.
    seat.withdraw("cup0");
    let restored = Arc::new(PgView::new(pool(), 2).await.unwrap());
    assert_eq!(
        restored
            .peer_entries(&owner, "guest")
            .await
            .unwrap()
            .unwrap()
            .len(),
        1
    );
    for _ in 0..2 {
        let worker = open(restored.clone());
        let cards = worker
            .peer_cards(&owner, Audience::Answer, Moment(10))
            .await
            .unwrap()
            .unwrap();
        assert!(cards.person.entries.is_empty());
        assert!(worker.next(&owner, At(10)).await.unwrap().is_none());
        assert!(
            restored
                .peer_entries(&owner, "guest")
                .await
                .unwrap()
                .unwrap()
                .is_empty()
        );
        restored.clear(&owner).await.unwrap();
    }
    std::fs::remove_dir_all(dir).unwrap();
}
