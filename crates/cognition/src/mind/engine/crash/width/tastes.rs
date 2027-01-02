// SPDX-License-Identifier: AGPL-3.0-only
//! The tastes a person keeps telling, for a host that wants to notice them.
use super::*;
use crate::mind::{
    claim::{Kind, Layer, Moment, Quote, Ref, Span, Standing, Verdict, Visibility, Why},
    engine::{
        Recurring,
        ledger::claim_record,
        peer::{Dreamer, Experience},
        record,
    },
    workspace::WorkspaceScope,
};
use psys_outlets::{Cancel, outlets::Cx, past::Of};

/// Each word is a line of the person, in this order.
struct Table {
    _dir: Scratch,
    seat: Arc<Seat>,
    talk: Stretch,
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

impl Table {
    fn new(lines: &[&str]) -> Self {
        let dir = Scratch::new();
        let seat = Arc::new(Seat::open(&dir.0));
        block(seat.start(NAME)).unwrap();
        let lines = lines.iter().enumerate().map(|(i, text)| Line {
            source: source(&format!("line-{i}")),
            what: What::Said {
                by: By::Person,
                text: (*text).into(),
            },
            at: At(1 + i as u64),
            of: None,
            utc_offset_min: None,
        });
        let talk = Stretch {
            source: source("talk"),
            session: "session".into(),
            lines: lines.collect(),
        };
        Self {
            _dir: dir,
            seat,
            talk,
        }
    }

    fn engine(&self) -> Engine {
        Engine::new(
            self.seat.clone(),
            Arc::new(Talks(vec![self.talk.clone()])),
            Arc::new(MemoryView::default()),
            "offline".into(),
        )
    }

    fn write(&self, key: String, basis: Vec<SourceRef>, row: Proposal) -> u64 {
        let ledger = block(self.engine().ledger(&owner())).unwrap();
        let step = ledger.step(&owner(), key, basis);
        write(&self.seat, lease(&self.seat, step, NOW), vec![row]);
        snapshot(&self.seat).rows.last().unwrap().seq
    }

    /// An opinion that quotes the whole of one line.
    fn like(&self, line: usize, adjust: impl FnOnce(&mut Claim)) -> u64 {
        let What::Said { text, .. } = &self.talk.lines[line].what else {
            panic!()
        };
        let mut claim = Claim {
            confidence: None,
            other: false,
            visibility: Visibility::Shared,
            layer: Layer::Personal,
            revision_state: None,
            kind: Kind::Opinion,
            holder: owner().person().into(),
            origin: None,
            text: text.clone(),
            relation: None,
            about: vec![],
            held: Span::default(),
            said_at: Some(Moment(1 + line as i64)),
            utc_offset_min: None,
            held_utc_offset_min: None,
            learned_at: Moment(500),
            fiction: false,
            evidence: vec![Quote {
                line: Ref::from(&self.talk.lines[line].source),
                start: 0,
                end: text.len().try_into().unwrap(),
            }],
            derived_from: vec![],
            replaces: None,
        };
        adjust(&mut claim);
        let key = format!("think/1/like/{line}/{}", claim.text.len());
        self.write(key, claim.rests_on(), claim_record(&claim))
    }

    fn judge(&self, earlier: u64, later: u64, standing: Standing) {
        let verdict = Verdict {
            earlier: Ref::from(&record(earlier)),
            later: Ref::from(&record(later)),
            standing,
            boundary: None,
            learned_at: Moment(600),
        };
        let row = Proposal {
            kind: kind::VERDICT.into(),
            at: At(600),
            made_from: verdict.rests_on(),
            body: Json(json!(verdict).to_string()),
        };
        let key = format!("compare/1/{earlier}/{later}");
        self.write(key, verdict.rests_on(), row);
    }
}

fn tastes(engine: &Engine, repetitions: usize) -> Vec<Recurring> {
    let cx = Cx {
        now: NOW,
        utc_offset_min: None,
        deadline: At(NOW.0 + 3000),
        cancel: Cancel::default(),
    };
    let found = block(engine.recurring_tastes(&owner(), &cx, repetitions)).unwrap();
    found.unwrap()
}

fn cited(lines: &[usize]) -> Vec<SourceRef> {
    lines.iter().map(|n| source(&format!("line-{n}"))).collect()
}

#[test]
fn a_taste_told_on_separate_lines_is_reported_once_with_its_originals() {
    let t = Table::new(&["I love tea.", "Tea is my favourite.", "Tea again, please."]);
    let first = t.like(0, |_| {});
    assert!(tastes(&t.engine(), 2).is_empty());
    let second = t.like(1, |_| {});
    // Two statements that nobody compared may be two different tastes.
    assert!(tastes(&t.engine(), 2).is_empty());
    t.judge(first, second, Standing::Repeats);
    let twice = Recurring {
        text: "Tea is my favourite.".into(),
        lines: cited(&[0, 1]),
    };
    // One statement is never a habit, whatever the host asks for.
    for repetitions in 0..3 {
        assert_eq!(
            tastes(&t.engine(), repetitions),
            std::slice::from_ref(&twice)
        );
    }
    assert!(tastes(&t.engine(), 3).is_empty());
    let third = t.like(2, |_| {});
    t.judge(second, third, Standing::Repeats);
    let found = tastes(&t.engine(), 3);
    assert_eq!(found[0].lines, cited(&[0, 1, 2]));
    // A line that falls takes its share of the count with it.
    t.seat.withdraw("line-1").unwrap();
    assert!(tastes(&t.engine(), 3).is_empty());
}

#[test]
fn copies_relays_and_a_second_reading_of_one_line_do_not_count() {
    for of in [Of::Copy(source("line-0")), Of::Relay(source("line-0"))] {
        let mut t = Table::new(&["I love tea.", "I love tea."]);
        t.talk.lines[1].of = Some(of);
        let (first, second) = (t.like(0, |_| {}), t.like(1, |_| {}));
        t.judge(first, second, Standing::Repeats);
        assert!(tastes(&t.engine(), 2).is_empty());
    }
    let t = Table::new(&["I love tea."]);
    let first = t.like(0, |_| {});
    let second = t.like(0, |claim| claim.text = "Nia loves tea".into());
    t.judge(first, second, Standing::Repeats);
    assert!(tastes(&t.engine(), 2).is_empty());
}

#[test]
fn only_the_persons_own_shared_and_current_opinions_count() {
    type Change = fn(&mut Claim);
    let changes: [(&str, Change); 7] = [
        ("a fact", |c| c.kind = Kind::Fact),
        ("someone else's", |c| c.holder = "Ben".into()),
        ("the agent's", |c| c.holder = owner().agent().into()),
        ("private", |c| c.visibility = Visibility::Private),
        ("fiction", |c| c.fiction = true),
        ("over", |c| c.held.to = Some(Moment(10))),
        ("later", |c| c.held.from = Some(Moment(1_000_000))),
    ];
    for (name, change) in changes {
        let t = Table::new(&["I love tea.", "Tea is my favourite."]);
        let (first, second) = (t.like(0, |_| {}), t.like(1, change));
        t.judge(first, second, Standing::Repeats);
        assert!(tastes(&t.engine(), 2).is_empty(), "{name}");
    }
}

#[test]
fn a_change_of_mind_starts_the_count_again() {
    let t = Table::new(&[
        "I love tea.",
        "Tea is my favourite.",
        "I no longer like tea.",
        "I like tea after all.",
        "Tea is good again.",
    ]);
    let (first, second) = (t.like(0, |_| {}), t.like(1, |_| {}));
    t.judge(first, second, Standing::Repeats);
    assert_eq!(tastes(&t.engine(), 2).len(), 1);
    // The earlier statement still stands on its own, but the person took it back.
    let third = t.like(2, |_| {});
    t.judge(second, third, Standing::Replaces(Why::Changed));
    assert!(tastes(&t.engine(), 2).is_empty());
    let fourth = t.like(3, |_| {});
    t.judge(third, fourth, Standing::Replaces(Why::Changed));
    t.judge(second, fourth, Standing::Repeats);
    assert!(tastes(&t.engine(), 2).is_empty());
    let fifth = t.like(4, |_| {});
    t.judge(fourth, fifth, Standing::Repeats);
    let found = tastes(&t.engine(), 2);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].text, "Tea is good again.");
    assert_eq!(found[0].lines, cited(&[3, 4]));
}

#[test]
fn an_open_dispute_holds_a_taste_back() {
    let t = Table::new(&["I love tea.", "Tea is my favourite.", "Tea is awful."]);
    let (first, second) = (t.like(0, |_| {}), t.like(1, |_| {}));
    t.judge(first, second, Standing::Repeats);
    let third = t.like(2, |_| {});
    t.judge(second, third, Standing::Undecided);
    assert!(tastes(&t.engine(), 2).is_empty());
}

#[test]
fn a_withdrawn_message_and_a_project_opinion_are_left_out() {
    let t = Table::new(&["I love tea.", "Tea is my favourite.", "Answer about tea."]);
    let (first, second) = (t.like(0, |_| {}), t.like(1, |_| {}));
    t.judge(first, second, Standing::Repeats);
    let withdrawn = |id: &'static str| t.engine().with_withdrawn(move |line| line.id == id);
    assert_eq!(tastes(&withdrawn("line-2"), 2).len(), 1);
    assert!(tastes(&withdrawn("line-0"), 2).is_empty());

    for (layer, count) in [(Layer::Personal, 1), (Layer::Workspace, 0)] {
        let t = Table::new(&["I love tea.", "Tea is my favourite."]);
        let first = t.like(0, |claim| claim.layer = layer);
        let second = t.like(1, |claim| claim.layer = layer);
        t.judge(first, second, Standing::Repeats);
        assert_eq!(tastes(&t.engine(), 2).len(), 1);
        let scoped = t.engine().with_workspace(WorkspaceScope::nowhere());
        assert_eq!(tastes(&scoped, 2).len(), count, "{layer:?}");
    }
}

#[test]
fn a_taste_concluded_by_the_dreamer_joins_unless_it_was_told_outright() {
    let t = Table::new(&["I had tea for its scent.", "I chose tea for its warmth."]);
    let mut policy = Dreamer::new(owner(), NOW);
    policy.sessions.insert("session".into());
    for (i, line) in t.talk.lines.iter().enumerate() {
        t.like(i, |claim| claim.kind = Kind::Event);
        let What::Said { text, .. } = &line.what else {
            panic!()
        };
        let experience = Experience {
            id: i as u64,
            reason: 0..text.len(),
        };
        policy
            .experiences
            .insert(Ref::from(&line.source), experience);
    }
    let engine = || t.engine().with_dreamer(policy.clone());
    let answers = [
        json!({"observations":[{"kind":"taste","topic":"tea","text":"Likes tea."}]}),
        json!({"observations":[{"kind":"taste","topic":"tea","text":"Likes tea."}]}),
        json!({"patterns":[{"text":"Enjoys tea.","confidence":"high"}]}),
    ];
    let worker = engine();
    for answer in answers {
        loop {
            let (step, run) = match block(worker.next(&owner(), NOW)).unwrap().unwrap() {
                Todo::Ask(step, runs) => (step, *runs.first),
                Todo::Ready(step, rows) => {
                    write(&t.seat, lease(&t.seat, step, NOW), rows);
                    continue;
                }
            };
            let drawing = run.label == "form_draw";
            let answer = if drawing {
                Json(json!({"claims":[]}).to_string())
            } else {
                Json(answer.to_string())
            };
            let asked = Asked {
                run: &run,
                answer: &answer,
            };
            let rows = worker.read(&step, &[asked]).unwrap();
            write(&t.seat, lease(&t.seat, step, NOW), rows);
            if !drawing {
                break;
            }
        }
    }
    let found = tastes(&engine(), 2);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].text, "Enjoys tea.");
    assert_eq!(found[0].lines, cited(&[0, 1]));
    assert!(tastes(&engine(), 3).is_empty());
    assert!(tastes(&t.engine(), 2).is_empty());
}
