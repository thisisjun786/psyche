// SPDX-License-Identifier: AGPL-3.0-only
//! Storing conversations asks only for extraction. Recall shows dated states
//! side by side and has at most one pair compared, whose verdict is kept.
use super::*;
use crate::mind::{
    claim::{Claim, Ref, Standing, Verdict, Why},
    period::{Duplicate, Period},
    ports::{Embed, PortError, Use},
    reading::Reading,
    recall::MemoryView,
};
use psys_outlets::{
    BoxFuture, Cancel, Json,
    outlets::{Cx, Heard, HeardIn, Outlet, Plug, SourceRef},
    past::{By, Line, Past, Stretch, What},
    run::Private,
};
use serde_json::{Value, json};

const DAY: u64 = 86_400_000;
const JANUARY: u64 = 1_736_000_000_000;
const MAY: u64 = JANUARY + 120 * DAY;

/// One session per line: identity, time and words.
struct Talks(Vec<(&'static str, u64, &'static str)>);

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

impl Past for Talks {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async {
            Ok(self
                .0
                .iter()
                .map(|(id, at, _)| (source(&format!("talk-{id}")), At(*at)))
                .collect())
        })
    }

    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        wanted: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move {
            Ok(self
                .0
                .iter()
                .find(|(id, ..)| wanted.id == format!("talk-{id}"))
                .map(|(id, at, text)| Stretch {
                    source: wanted.clone(),
                    session: format!("session-{id}"),
                    lines: vec![Line {
                        of: None,
                        utc_offset_min: None,
                        source: source(id),
                        at: At(*at),
                        what: What::Said {
                            by: By::Person,
                            text: (*text).into(),
                        },
                    }],
                }))
        })
    }
}

/// Every sentence about tea points the same way. Others stand apart.
struct Vectors;

impl Embed for Vectors {
    fn name(&self) -> &str {
        "fixture"
    }
    fn dims(&self) -> usize {
        3
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        _: Use,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        Box::pin(async move {
            Ok(texts
                .iter()
                .map(|t| {
                    if t.contains("tea") {
                        vec![1.0, if t.contains("enjoys") { 0.1 } else { 0.0 }, 0.0]
                    } else {
                        vec![0.0, 0.0, 1.0]
                    }
                })
                .collect())
        })
    }
}

struct Run {
    _dir: Scratch,
    seat: Arc<Seat>,
    engine: Engine,
    /// Labels of the requests a host would have sent.
    asked: Vec<String>,
}

fn open(talks: Vec<(&'static str, u64, &'static str)>, embed: bool) -> Run {
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    let mut engine = Engine::new(
        seat.clone(),
        Arc::new(Talks(talks)),
        Arc::new(MemoryView::default()),
        "fixture".into(),
    )
    .with_thought(Arc::new(Reading))
    .with_thought(Arc::new(Duplicate));
    if embed {
        engine = engine.with_embed(Arc::new(Vectors));
    }
    Run {
        _dir: dir,
        seat,
        engine,
        asked: vec![],
    }
}

fn extraction(run: &Private, held: bool) -> Value {
    let input: Value = serde_json::from_str(&run.input).unwrap();
    let claims: Vec<_> = input["new"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| !row["text"].as_str().unwrap().ends_with('?'))
        .map(|row| {
            let mut claim = json!({"line":row["line"],"text":row["text"],
                "holder":row["speaker"],"kind":"fact"});
            if held {
                claim["from"] = row["date"].clone();
            }
            claim
        })
        .collect();
    json!({"claims":claims})
}

impl Run {
    /// Do all the work the engine offers, answering like a careful model.
    fn settle(&mut self, held: bool) {
        for _ in 0..256 {
            let Some(todo) = block(self.engine.next(&owner(), NOW)).unwrap() else {
                return;
            };
            self.step(todo, held);
        }
        panic!("the worker did not settle");
    }

    fn step(&mut self, todo: Todo, held: bool) {
        let step = match &todo {
            Todo::Ask(step, _) | Todo::Ready(step, _) => step.clone(),
        };
        let Claimed::Yours(lease) = block(self.seat.claim(step.clone(), NOW, HOLD, 3)).unwrap()
        else {
            panic!("no lease")
        };
        let rows = match todo {
            Todo::Ready(_, rows) => rows,
            Todo::Ask(_, runs) => {
                let run = &*runs.first;
                self.asked.push(run.label.clone());
                let answer = match run.label.as_str() {
                    "form_draw" => extraction(run, held),
                    "moirai_period" => json!({"through":0,"others":"compatible",
                        "answers":[{"id":0,"decision":"changed","correction":""}]}),
                    label => panic!("unexpected request {label}"),
                };
                let answer = Json(answer.to_string());
                let asked = [Asked {
                    run,
                    answer: &answer,
                }];
                self.engine.read(&step, &asked).unwrap()
            }
        };
        let done =
            crate::mind::authority::publish_past(self.seat.as_ref(), lease, rows, NOW, HOLD, 3);
        assert!(matches!(block(done).unwrap(), Committed::Written(_)));
    }

    fn count(&self, label: &str) -> usize {
        self.asked.iter().filter(|l| *l == label).count()
    }

    fn hear(&self, session: &str, words: &str) -> Value {
        let input = HeardIn {
            owner: owner(),
            session: session.into(),
            words: words.into(),
        };
        let now = At(MAY + 30 * DAY);
        let cx = Cx {
            utc_offset_min: None,
            now,
            deadline: At(now.0 + Heard::LIMIT_MS),
            cancel: Cancel::default(),
        };
        let notes = block(Plug::<Heard>::at(&self.engine, &input, &cx)).unwrap();
        assert_eq!(notes.len(), 1, "nothing recalled for {words}");
        serde_json::from_str(&notes[0].text).unwrap()
    }

    fn claims(&self) -> Vec<(u64, Claim)> {
        snapshot(&self.seat)
            .rows
            .into_iter()
            .filter(|r| r.proposal.kind == kind::CLAIM)
            .map(|r| (r.seq, serde_json::from_str(&r.proposal.body.0).unwrap()))
            .collect()
    }

    fn verdicts(&self) -> Vec<(Vec<SourceRef>, Verdict)> {
        snapshot(&self.seat)
            .rows
            .into_iter()
            .filter(|r| r.proposal.kind == kind::VERDICT)
            .map(|r| {
                let verdict = serde_json::from_str(&r.proposal.body.0).unwrap();
                (r.proposal.made_from, verdict)
            })
            .collect()
    }
}

fn moved() -> Vec<(&'static str, u64, &'static str)> {
    vec![
        ("jan", JANUARY, "Nia lives in Seoul."),
        ("cat", JANUARY + DAY, "Nia has a grey cat."),
        ("may", MAY, "Nia lives in Busan."),
    ]
}

#[test]
fn storing_sessions_asks_only_for_extraction() {
    for embed in [false, true] {
        let mut run = open(moved(), embed);
        run.settle(false);
        assert_eq!(run.asked, ["form_draw"; 3]);
        assert_eq!(run.claims().len(), 3);
        assert!(run.verdicts().is_empty());
    }
}

#[test]
fn an_attached_period_still_compares_while_storing() {
    let talks = vec![
        ("jan", JANUARY, "Nia commutes downtown toward Seoul."),
        ("may", MAY, "Nia commutes downtown toward Busan."),
    ];
    let mut run = open(talks, false);
    run.engine = run.engine.with_thought(Arc::new(Period));
    let mut compared = false;
    for _ in 0..16 {
        let Some(todo) = block(run.engine.next(&owner(), NOW)).unwrap() else {
            break;
        };
        if let Todo::Ask(_, runs) = &todo
            && runs.first.label == "moirai_period"
        {
            compared = true;
            break;
        }
        run.step(todo, false);
    }
    assert!(compared);
}

#[test]
fn a_repeated_statement_is_linked_without_a_model_and_survives_the_first() {
    let mut run = open(
        vec![
            ("one", JANUARY, "Nia likes green tea."),
            ("two", MAY, "Nia enjoys green tea."),
            ("far", MAY + DAY, "Nia has a grey cat."),
        ],
        true,
    );
    run.settle(false);
    assert_eq!(run.asked, ["form_draw"; 3]);
    let claims = run.claims();
    let verdicts = run.verdicts();
    assert_eq!(verdicts.len(), 1);
    let (sources, verdict) = &verdicts[0];
    assert_eq!(verdict.standing, Standing::Repeats);
    let ends = [&claims[0], &claims[1]].map(|(seq, _)| super::super::record(*seq));
    assert_eq!(*sources, ends);
    // Both originals keep their own words and evidence.
    assert_eq!(claims[0].1.evidence[0].line, Ref::from(&source("one")));
    assert_eq!(claims[1].1.evidence[0].line, Ref::from(&source("two")));
    let data = run.hear("a", "Which tea does Nia like?");
    let entry = data["memory_data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e.to_string().contains("also_said"))
        .expect("repeats share an entry");
    assert_eq!(entry.as_array().unwrap().len(), 1);

    run.seat.withdraw("one").unwrap();
    run.settle(false);
    let left: Vec<_> = run.claims().into_iter().map(|(_, c)| c.text).collect();
    assert_eq!(left, ["Nia enjoys green tea.", "Nia has a grey cat."]);
    assert!(run.verdicts().is_empty());
    assert_eq!(run.asked, ["form_draw"; 3]);
    let data = run.hear("b", "Which tea does Nia like?").to_string();
    assert!(data.contains("enjoys") && !data.contains("likes"));
}

#[test]
fn a_repeat_is_found_behind_many_closer_lines() {
    let ask = |i: usize| -> &'static str { format!("q{i}").leak() };
    let mut talks = vec![("one", JANUARY, "Nia likes green tea.")];
    // Either claim has more than one page of lines closer than the other claim.
    let asked = ["Nia likes green tea?", "Nia enjoys green tea?"];
    talks.extend((0..140).map(|i| (ask(i), JANUARY + DAY, asked[i % 2])));
    talks.push(("two", MAY, "Nia enjoys green tea."));
    let mut run = open(talks, true);
    run.settle(false);
    assert_eq!(run.claims().len(), 2);
    assert_eq!(run.verdicts().len(), 1);
}

#[test]
fn a_repeat_links_to_a_statement_whose_own_comparison_was_given_up() {
    let mut run = open(
        vec![
            ("one", JANUARY, "Nia likes green tea."),
            ("two", MAY, "Nia enjoys green tea."),
        ],
        true,
    );
    while run.claims().len() < 2 {
        let todo = block(run.engine.next(&owner(), NOW)).unwrap().unwrap();
        run.step(todo, false);
    }
    block(run.engine.follow(&owner(), &Cancel::default())).unwrap();
    let mut ledger = block(run.engine.ledger(&owner())).unwrap();
    let given_up = [run.claims()[0].0].into();
    let none = super::super::link::Pairs::default();
    let work = block(run.engine.think(&owner(), &mut ledger, 1, &none, &given_up)).unwrap();
    let linked = work.iter().any(|w| {
        matches!(w, super::super::Work::Ready(step, rows)
            if step.key.0.contains("duplicate") && rows.iter().any(|r| r.kind == kind::VERDICT))
    });
    assert!(linked);
}

#[test]
fn undated_states_are_shown_with_dates_and_compared_once() {
    let mut run = open(moved(), false);
    run.settle(false);
    let now = run.hear("a", "Where does Nia live now?");
    let text = now.to_string();
    assert!(text.contains("Seoul") && text.contains("Busan"), "{text}");
    assert!(
        text.contains("2025-01-04") && text.contains("2025-05-04"),
        "{text}"
    );
    assert!(
        now["guide"].as_str().unwrap().contains("most recent state"),
        "{text}"
    );
    // Recall itself neither asked nor wrote.
    assert_eq!(run.asked, ["form_draw"; 3]);
    run.settle(false);
    assert_eq!(run.count("moirai_period"), 1);
    // Neither start is known, so the order of reports proves no transition.
    assert_eq!(run.verdicts()[0].1.standing, Standing::Undecided);
    run.hear("b", "Where does Nia live now?");
    run.settle(false);
    assert_eq!(run.count("moirai_period"), 1);
}

#[test]
fn a_move_answers_present_and_past_questions_and_falls_with_either_source() {
    let mut run = open(moved(), false);
    run.settle(true);
    assert_eq!(run.asked, ["form_draw"; 3]);
    run.hear("a", "Where does Nia live now?");
    run.settle(true);
    assert_eq!(run.count("moirai_period"), 1);
    let verdicts = run.verdicts();
    assert_eq!(verdicts.len(), 1);
    assert_eq!(verdicts[0].1.standing, Standing::Replaces(Why::Changed));
    assert_eq!(verdicts[0].0.len(), 2);

    let now = run.hear("b", "Where does Nia live now?").to_string();
    assert!(now.contains("Busan") && !now.contains("Seoul"), "{now}");
    let past = run.hear("c", "Where did Nia live before?").to_string();
    assert!(past.contains("Seoul") && past.contains("Busan"), "{past}");
    run.settle(true);
    assert_eq!(
        run.count("moirai_period"),
        1,
        "a kept verdict is not asked again"
    );

    // Forgetting the later line restores the earlier state, and nothing else.
    run.seat.withdraw("may").unwrap();
    run.settle(true);
    assert!(run.verdicts().is_empty());
    let texts: Vec<_> = run.claims().into_iter().map(|(_, c)| c.text).collect();
    assert_eq!(texts, ["Nia lives in Seoul.", "Nia has a grey cat."]);
    let now = run.hear("d", "Where does Nia live now?").to_string();
    assert!(now.contains("Seoul") && !now.contains("Busan"), "{now}");
    run.settle(true);
    assert_eq!(run.count("moirai_period"), 1);
}

#[test]
fn a_noticed_pair_that_was_withdrawn_is_never_asked() {
    let mut run = open(moved(), false);
    run.settle(false);
    run.hear("a", "Where does Nia live now?");
    run.seat.withdraw("jan").unwrap();
    assert!(block(run.engine.adjudicate(&owner())).unwrap().is_none());
    run.settle(false);
    assert_eq!(run.asked, ["form_draw"; 3]);
}

#[test]
fn a_waiting_host_can_take_the_comparison_alone() {
    let mut run = open(moved(), false);
    assert!(block(run.engine.adjudicate(&owner())).unwrap().is_none());
    run.settle(true);
    run.hear("a", "Where does Nia live now?");
    let todo = block(run.engine.adjudicate(&owner())).unwrap().unwrap();
    run.step(todo, true);
    assert_eq!(run.verdicts().len(), 1);
    assert!(block(run.engine.adjudicate(&owner())).unwrap().is_none());
    // A step the host gave up is settled too. It leaves both states standing.
    let mut run = open(moved(), false);
    run.settle(true);
    run.hear("a", "Where does Nia live now?");
    let Todo::Ask(step, _) = block(run.engine.adjudicate(&owner())).unwrap().unwrap() else {
        panic!("expected a comparison")
    };
    let Claimed::Yours(lease) = block(run.seat.claim(step.clone(), NOW, HOLD, 3)).unwrap() else {
        panic!("no lease")
    };
    let rows = run.engine.give_up(&step);
    block(run.seat.commit(lease, rows)).unwrap();
    run.hear("b", "Where does Nia live now?");
    assert!(block(run.engine.adjudicate(&owner())).unwrap().is_none());
}
