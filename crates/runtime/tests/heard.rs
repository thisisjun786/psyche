// SPDX-License-Identifier: AGPL-3.0-only
use psyche_outlets::{
    BoxFuture,
    outlets::{Cx, Heard, HeardIn, Plug, PlugError, Plugs},
};
use psyche_permission::{Gate, Rules};
use psyche_record::{FileStore, Session};
use psyche_runtime::host::{
    dispatch::Dispatcher,
    session::{Error, SessionOutlets},
};
use psyche_types::*;

struct Deny;
impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}
struct News(&'static str);
impl Plug<Heard> for News {
    fn name(&self) -> &str {
        self.0
    }
    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            let note = |text: &str| Note {
                text: text.into(),
                from: vec![],
                seen: Seen::Everyone,
            };
            if self.0 == "date" {
                return Ok(vec![note("today")]);
            }
            if input.words == "empty" {
                return Ok(vec![]);
            }
            let mut last = note(if input.words == "B" {
                "excited"
            } else if input.words == "space" {
                "blue sky"
            } else if input.words == "tabs" {
                "blue\t \nsky"
            } else {
                "calm"
            });
            if input.words == "private" {
                last.seen = Seen::ModelOnly;
            }
            if input.words == "sourced" {
                last.from.push(SourceRef {
                    id: "news".into(),
                    revision: 1,
                });
            }
            Ok(vec![note("mood"), last])
        })
    }
}

fn opening(key: &SessionKey) -> Opening {
    Opening {
        affinity: key.clone(),
        format: Format::Responses,
        model: "m".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 20,
        lane: Lane("chat".into()),
        fixed: "f".into(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        grant: ChildGrant {
            folder: "/work".into(),
            tools: vec![],
            limits: Limits {
                turns: 4,
                retries: 1,
                deaths: 1,
                all_deaths: 2,
                ms: 5000,
            },
        },
        parent: None,
    }
}

// Reopen and reassemble between every two messages. Compare whole answers
// in the journal as well as their placement in the actual model request.
async fn run(inputs: &[&str]) -> Vec<String> {
    run_with_hidden(inputs, &[]).await
}

async fn run_with_hidden(inputs: &[&str], hidden: &[&str]) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("record");
    let key = SessionKey {
        owner: Owner::new("app", "reader", "guide").unwrap(),
        name: "one".into(),
    };
    let gate = Gate::new(Box::new(Deny));
    let mut sent = Vec::new();
    for (n, input) in inputs.iter().enumerate() {
        let mut s = Session::open(
            key.clone(),
            RunId(1),
            &gate,
            FileStore::open(&path).unwrap(),
        )
        .await
        .unwrap()
        .with_hidden(hidden.iter().map(|value| value.to_string()).collect());
        if n == 0 {
            s.record(Entry::Opened(Box::new(opening(&key))))
                .await
                .unwrap();
        }
        if *input == "cut" {
            let cut = s.items().unwrap().last().unwrap().seq;
            s.record(Entry::Shortened(Shortened {
                views: vec![],
                cut,
                summary: "summary".into(),
                from: vec![],
                notes: vec![],
                anchors: Anchors::default(),
                reason: "manual".into(),
            }))
            .await
            .unwrap();
            continue;
        }
        if matches!(*input, "withdraw" | "withdraw other revision") {
            s.record(Entry::Withdrawn {
                source: SourceRef {
                    id: "news".into(),
                    revision: if *input == "withdraw" { 1 } else { 2 },
                },
            })
            .await
            .unwrap();
            continue;
        }
        let plugs = Dispatcher::new(Plugs {
            heard: vec![Box::new(News("date")), Box::new(News("news"))],
            ..Default::default()
        })
        .unwrap();
        let id = MessageId(n as u64);
        s.record(Entry::Words(Message {
            id,
            delivery: Delivery::Immediate,
            text: input.to_string(),
        }))
        .await
        .unwrap();
        let before = s.items().unwrap().len();
        SessionOutlets {
            session: &mut s,
            plugs: &plugs,
            cancel: &Cancel::default(),
        }
        .place(id)
        .await
        .unwrap();
        let items = s.items().unwrap();
        assert_eq!(s.read().len(), items.len(), "no metadata for empty answers");
        if *input == "empty" {
            assert!(matches!(
                &items[before..],
                [Item {
                    event: Entry::Placed(_),
                    ..
                }]
            ));
        }
        let (_, r, _) = psyche_outlets::replay::replay(&key, items).unwrap();
        let mut blocks = vec![Block::Text(input.to_string())];
        for item in &items[before..] {
            if let Entry::Note(_, note) = &item.event {
                sent.push(note.text.clone());
                if !inputs[..n].contains(&"withdraw") || note.from.is_empty() {
                    blocks.push(Block::Text(note.text.clone()));
                }
            }
        }
        assert_eq!(r.messages.last().unwrap().blocks, blocks);
    }
    sent
}
#[tokio::test]
async fn same_answer_twice_is_appended_once() {
    assert_eq!(run(&["A", "A", "A"]).await, ["today", "mood", "calm"]);
}
#[tokio::test]
async fn withdrawing_a_different_revision_keeps_the_previous_answer() {
    assert_eq!(
        run(&["sourced", "withdraw other revision", "sourced"]).await,
        ["today", "mood", "calm"]
    );
}
#[tokio::test]
async fn a_b_a_keeps_all_three_answers() {
    assert_eq!(
        run(&["A", "B", "A"]).await,
        ["today", "mood", "calm", "mood", "excited", "mood", "calm"]
    );
}
#[tokio::test]
async fn shortened_away_answer_is_added_again() {
    assert_eq!(
        run(&["A", "cut", "A"]).await,
        ["today", "mood", "calm", "today", "mood", "calm"]
    );
}
#[tokio::test]
async fn equality_includes_visibility_sources_and_all_notes() {
    assert_eq!(
        run(&["A", "private", "sourced", "withdraw", "sourced"]).await,
        [
            // The group is recorded again, but the withdrawn member has no body.
            "today", "mood", "calm", "mood", "calm", "mood", "calm", "mood", ""
        ]
    );
}
#[tokio::test]
async fn empty_answer_does_not_replace_the_last_appended_answer() {
    assert_eq!(run(&["A", "empty", "A"]).await, ["today", "mood", "calm"]);
}
#[tokio::test]
async fn changed_answer_after_silence_is_appended() {
    assert_eq!(
        run(&["A", "empty", "B"]).await,
        ["today", "mood", "calm", "mood", "excited"]
    );
}

const MASK: &str = "«redacted-secret»";

#[tokio::test]
async fn repeated_masked_text_and_plug_name_survive_reopen() {
    for hidden in [&["calm"][..], &["news"][..], &["news", "calm"][..]] {
        let text = if hidden.contains(&"calm") {
            MASK
        } else {
            "calm"
        };
        assert_eq!(
            run_with_hidden(&["A", "empty", "A"], hidden).await,
            ["today", "mood", text]
        );
    }
}

#[tokio::test]
async fn whitespace_variants_compare_as_stored_without_changing_plain_text() {
    assert_eq!(
        run_with_hidden(&["tabs", "space", "B", "tabs"], &["blue sky"]).await,
        ["today", "mood", MASK, "mood", "excited", "mood", MASK]
    );
    assert_eq!(
        run(&["tabs", "space"]).await,
        ["today", "mood", "blue\t \nsky", "mood", "blue sky"]
    );
}

#[tokio::test]
async fn masked_groups_return_after_shortening_or_source_withdrawal() {
    assert_eq!(
        run_with_hidden(&["A", "A", "cut", "A", "A"], &["calm"]).await,
        ["today", "mood", MASK, "today", "mood", MASK]
    );
    assert_eq!(
        run_with_hidden(
            &[
                "sourced",
                "withdraw other revision",
                "sourced",
                "withdraw",
                "sourced"
            ],
            &["calm"]
        )
        .await,
        ["today", "mood", MASK, "mood", ""]
    );
    assert_eq!(
        run_with_hidden(&["A", "private", "sourced", "sourced"], &["calm"]).await,
        ["today", "mood", MASK, "mood", MASK, "mood", MASK]
    );
}

#[tokio::test]
async fn colliding_stored_names_refuse_placement_before_any_notes_are_written() {
    let dir = tempfile::tempdir().unwrap();
    let key = SessionKey {
        owner: Owner::new("app", "reader", "guide").unwrap(),
        name: "one".into(),
    };
    let gate = Gate::new(Box::new(Deny));
    let mut session = Session::open(
        key.clone(),
        RunId(1),
        &gate,
        FileStore::open(dir.path().join("record")).unwrap(),
    )
    .await
    .unwrap()
    .with_hidden(vec!["date".into(), "news".into()]);
    let plugs = Dispatcher::new(Plugs {
        heard: vec![Box::new(News("date")), Box::new(News("news"))],
        ..Default::default()
    })
    .unwrap();
    let cancel = Cancel::default();
    let mut outlets = SessionOutlets {
        session: &mut session,
        plugs: &plugs,
        cancel: &cancel,
    };
    let settings = opening(&key);
    assert_eq!(outlets.open(settings).await, Err(Error::AmbiguousNoteNames));
    assert!(session.items().unwrap().is_empty());
    // A session owner can also supply an already-open journal.
    session
        .record(Entry::Opened(Box::new(opening(&key))))
        .await
        .unwrap();
    let id = MessageId(1);
    session
        .record(Entry::Words(Message {
            id,
            delivery: Delivery::Immediate,
            text: "A".into(),
        }))
        .await
        .unwrap();
    let before = session.items().unwrap().to_vec();
    let mut outlets = SessionOutlets {
        session: &mut session,
        plugs: &plugs,
        cancel: &cancel,
    };
    assert_eq!(outlets.place(id).await, Err(Error::AmbiguousNoteNames));
    assert_eq!(session.items().unwrap(), before);
}
