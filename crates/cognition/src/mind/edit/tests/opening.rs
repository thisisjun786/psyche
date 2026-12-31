// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::outlets::{Cx, Heard, Note, OpeningIn, Outlet, Plug, Shortening, ShorteningIn};
use serde_json::{Value, json};

fn requests(n: usize, mut adjust: impl FnMut(usize, &mut Claim)) -> Fixture {
    let f = setup(Kind::Fact);
    let mut template = f.list().claims.remove(0).claim;
    template.about.clear();
    template.relation = None;
    f.seat.withdraw("first");
    let mut batch = vec![];
    for i in 1..=n {
        let mut c = template.clone();
        c.text = format!("Use metric units for project {i:03}.");
        c.said_at = Some(Moment(i as i64));
        c.learned_at = Moment(500 + i as i64);
        adjust(i, &mut c);
        c.evidence[0].line = Ref::from(&source(&format!("request{i}")));
        c.evidence[0].end = c.text.len().try_into().unwrap();
        batch.push(Proposal {
            kind: kind::CLAIM.into(),
            at: At(500 + i as u64),
            made_from: c.rests_on(),
            body: Json(json!(c).to_string()),
        });
    }
    write(&*f.seat, "requests", batch);
    f
}

fn open(engine: &Engine, chars: usize) -> Vec<Note> {
    open_at(engine, chars, 1)
}

pub(super) fn open_at(engine: &Engine, chars: usize, now: u64) -> Vec<Note> {
    let _clock = crate::mind::clock::freeze();
    let notes = block(engine.opening(
        &OpeningIn {
            owner: owner(),
            session: "next".into(),
        },
        &Cx {
            now: At(now),
            utc_offset_min: None,
            deadline: At(now + 3000),
            cancel: Cancel::default(),
        },
        chars,
    ))
    .unwrap();
    assert!(notes.iter().map(|n| n.text.chars().count()).sum::<usize>() <= chars);
    notes
}

fn body(notes: &[Note]) -> Value {
    assert_eq!(notes.len(), 1);
    serde_json::from_str(&notes[0].text).unwrap()
}

#[test]
fn a_dated_request_carries_its_offset_only_when_known() {
    let texts = [None, Some(540)].map(|offset| {
        let f = requests(1, |_, c| {
            c.held.from = Some(Moment(500));
            c.utc_offset_min = offset;
        });
        open_at(&f.follow().0, 16000, 1000)[0].text.clone()
    });
    assert!(!texts[0].contains("utc_offset_min"));
    assert!(texts[1].contains(r#""utc_offset_min":540"#), "{}", texts[1]);
    assert_eq!(texts[1].replace(r#","utc_offset_min":540"#, ""), texts[0]);
}

#[test]
fn expired_requests_are_neither_selected_nor_counted() {
    let f = requests(3, |i, c| match i {
        2 => c.held.to = Some(Moment(999)),
        3 => c.held.to = Some(Moment(1000)),
        _ => {}
    });
    let engine = f.follow().0;
    let notes = open_at(&engine, 140, 1000);
    assert!(notes[0].text.contains("project 001"), "{}", notes[0].text);
    assert!(body(&notes).get("more_requests").is_none());
    assert_eq!(engine.path_counts().opening_omitted, 0);
    let engine = f.follow().0;
    assert_eq!(body(&open_at(&engine, 64, 1000))["more_requests"], 1);
    assert_eq!(engine.path_counts().opening_omitted, 1);
}

#[test]
fn scheduled_requests_follow_active_ones_until_the_inclusive_start() {
    let f = requests(3, |i, c| match i {
        2 => {
            c.held = Span {
                from: Some(Moment(900)),
                to: Some(Moment(1010)),
            }
        }
        3 => c.held.from = Some(Moment(1001)),
        _ => {}
    });
    let data = body(&open_at(&f.follow().0, 1000, 1000));
    let entries = &data["memory_data"];
    assert_eq!(entries[0]["held"], json!({"from":900,"to":1010}));
    assert_eq!(entries[1]["text"], "Use metric units for project 001.");
    assert_eq!(entries[2]["held"]["from"], 1001);
    assert_eq!(entries[2]["future"], true);
    let started = body(&open_at(&f.follow().0, 1000, 1001));
    assert_eq!(
        started["memory_data"][0]["text"],
        "Use metric units for project 003."
    );
    assert!(started["memory_data"][0].get("future").is_none());
}

#[test]
fn expired_newer_peers_cannot_suppress_live_requests() {
    for standing in [Standing::Repeats, Standing::Undecided] {
        let f = requests(2, |i, c| {
            if i == 2 {
                c.held.to = Some(Moment(900));
            }
        });
        decide(&f, 2, 3, standing);
        let engine = f.follow().0;
        let data = body(&open_at(&engine, 1000, 1000));
        assert_eq!(data["memory_data"].as_array().unwrap().len(), 1);
        assert_eq!(
            data["memory_data"][0]["text"],
            "Use metric units for project 001."
        );
        assert_eq!(engine.path_counts().opening_omitted, 0);
    }
}

#[test]
fn newest_survives_overflow_and_reopening_preserves_selection_and_ranges() {
    let f = requests(300, |_, _| {});
    let engine = f.follow().0;
    let notes = open(&engine, Heard::MAX_CHARS);
    let data = body(&notes);
    let entries = data["memory_data"].as_array().unwrap();
    println!(
        "opening capacity {}/300 in {} chars",
        entries.len(),
        Heard::MAX_CHARS
    );
    assert!(entries.len() < 300);
    assert_eq!(engine.path_counts().opening_omitted, 300 - entries.len());
    assert_eq!(notes, open(&f.follow().0, Heard::MAX_CHARS));
    for (i, entry) in entries.iter().enumerate() {
        let n = 300 - i;
        let text = format!("Use metric units for project {n:03}.");
        assert_eq!(entry["text"], text);
        let range = &data["moirai_ranges"][i];
        let index = range[0].as_u64().unwrap() as usize;
        assert_eq!(notes[0].from[index], record(n as u64 + 1));
        assert_eq!(range, &json!([index, 0, text.len()]));
        assert!(notes[0].from.contains(&source(&format!("request{n}"))));
    }
}

#[test]
fn report_time_wins_over_import_order_and_missing_time_uses_learning() {
    let f = requests(3, |i, c| {
        c.said_at = [Some(Moment(400)), None, Some(Moment(1))][i - 1];
    });
    let data = body(&open(&f.follow().0, 1000));
    let rows = &data["memory_data"];
    for (i, n) in [2, 1, 3].into_iter().enumerate() {
        assert_eq!(
            rows[i]["text"],
            format!("Use metric units for project {n:03}.")
        );
    }
}

#[test]
fn notice_alone_does_not_mark_a_request_as_delivered() {
    let f = requests(1, |_, c| c.text = "花".repeat(500));
    let engine = f.follow().0;
    assert!(open(&engine, 1).is_empty());
    assert_eq!(engine.path_counts().opening_omitted, 1);
    let small = open(&engine, 64);
    let data = body(&small);
    assert_eq!(data["more_requests"], 1);
    assert_eq!(data["moirai_ranges"], json!([]));
    assert_eq!(engine.path_counts().opening_omitted, 2);
    assert_eq!(
        body(&open(&engine, 1000))["memory_data"][0]["text"],
        "花".repeat(500)
    );
}

#[test]
fn only_one_live_copy_and_the_disputed_newer_word_take_space() {
    let f = requests(7, |i, c| {
        if i == 6 {
            c.held.to = Some(Moment(920));
        }
    });
    f.seat.withdraw("request7");
    for (a, b, standing) in [
        (2, 3, Standing::Replaces(Why::Corrected)),
        (3, 4, Standing::Repeats),
        (4, 5, Standing::Repeats),
        (6, 7, Standing::Undecided),
    ] {
        decide(&f, a, b, standing);
    }
    let data = body(&open(&f.follow().0, 2000));
    let rows = data["memory_data"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["text"], "Use metric units for project 006.");
    assert_eq!(rows[0]["held"], json!({"to":920}));
    assert_eq!(rows[0]["disputed"], true);
    assert_eq!(rows[0]["who"], "Ada");
    assert_eq!(rows[1]["text"], "Use metric units for project 004.");
    assert!(rows[1].get("said").is_none() && rows[1].get("held").is_none());
}

fn decide(f: &Fixture, a: u64, b: u64, standing: Standing) {
    let v = Verdict {
        earlier: Ref::from(&record(a)),
        later: Ref::from(&record(b)),
        standing,
        boundary: None,
        learned_at: Moment(801),
    };
    write(
        &*f.seat,
        &format!("pair{a}"),
        vec![Proposal {
            kind: kind::VERDICT.into(),
            at: At(801),
            made_from: v.rests_on(),
            body: Json(json!(v).to_string()),
        }],
    );
}

#[test]
fn oversized_request_leaves_room_for_smaller_entries_and_reports_the_gap() {
    let f = requests(2, |i, c| {
        if i == 2 {
            c.text = "花".repeat(500);
        }
    });
    let notes = open(&f.follow().0, 290);
    let data = body(&notes);
    assert_eq!(data["memory_data"].as_array().unwrap().len(), 1);
    assert!(notes[0].text.contains("project 001"));
    assert_eq!(data["more_requests"], 1);
    assert!(!notes[0].text.contains('花'));
}

#[test]
fn an_opening_does_not_repeat_an_interpretation_of_the_corrected_value() {
    let mut f = setup(Kind::Fact);
    f.journal = Journal::new("second", "Seoul");
    write(&*f.seat, "think/1/reading", vec![reading(&f)]);
    let engine = f.follow().0;
    assert!(
        open_at(&engine, 16000, 10)[0]
            .text
            .contains("enjoys living in Oslo")
    );
    block(f.edits.correct(&owner(), &f.journal, f.journal.edit(1, 2))).unwrap();
    let fresh = open_at(&f.follow().0, 16000, 40);
    assert!(fresh[0].text.contains("Seoul"));
    assert!(!fresh[0].text.contains("Oslo"));
}

#[test]
fn every_cut_offers_the_standing_requests_again_in_a_smaller_space() {
    let _clock = crate::mind::clock::freeze();
    let f = requests(200, |_, _| {});
    let engine = f.follow().0;
    let input = ShorteningIn {
        owner: owner(),
        session: "next".into(),
    };
    let cx = Cx {
        now: At(1000),
        utc_offset_min: None,
        deadline: At(4000),
        cancel: Cancel::default(),
    };
    let opened = open_at(&engine, 16000, 1000);
    let cut = || block(Plug::<Shortening>::at(&engine, &input, &cx)).unwrap();
    let kept = cut();
    assert!(kept[0].text.chars().count() <= crate::moirai::KEPT_CHARS);
    // The newest request comes first in both.
    let first = |notes: &[Note]| body(notes)["memory_data"][0].clone();
    assert_eq!(first(&kept), first(&opened));
    assert!(!kept[0].from.is_empty());
    assert_eq!(cut(), kept);
}

/// Several ended runs, each with its end, counting how often their words are read.
struct Runs {
    runs: Vec<(Stretch, u64)>,
    reads: std::sync::atomic::AtomicUsize,
}

impl Runs {
    fn new(runs: Vec<(Stretch, u64)>) -> Arc<Self> {
        Arc::new(Self {
            runs,
            reads: Default::default(),
        })
    }

    fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Past for Runs {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        let ended = self.runs.iter().map(|(s, at)| (s.source.clone(), At(*at)));
        Box::pin(std::future::ready(Ok(ended.collect())))
    }

    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        id: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let found = self.runs.iter().find(|(s, _)| s.source == *id);
        Box::pin(std::future::ready(Ok(found.map(|(s, _)| s.clone()))))
    }
}

fn run(session: &str, id: &str, text: &str) -> Stretch {
    let mut stretch = Journal::new(id, text).0;
    stretch.session = session.into();
    stretch
}

fn engine(f: &Fixture, past: Arc<Runs>) -> (Engine, Arc<MemoryView>) {
    let view = Arc::new(MemoryView::default());
    let engine = Engine::new(f.seat.clone(), past, view.clone(), "test".into());
    block(engine.follow(&owner(), &Cancel::default())).unwrap();
    (engine, view)
}

#[test]
fn an_opening_cites_the_exact_line_without_reading_the_runs_again() {
    let text = "Use metric units for project 001.";
    let f = requests(1, |_, _| {});
    let range = |notes: &[Note]| {
        let index = body(notes)["moirai_ranges"][0][0].as_u64().unwrap();
        notes[0].from[usize::try_from(index).unwrap()].clone()
    };
    let mut talks: Vec<_> = (0..20)
        .map(|n| (run(&format!("s{n}"), &format!("talk{n}"), "Hello."), n))
        .collect();
    let elsewhere = Runs::new(talks.clone());
    talks.push((run("asked", "request1", text), 20));
    let past = Runs::new(talks);
    let (worker, view) = engine(&f, past.clone());
    let before = past.reads();
    assert_eq!(before, 21);
    assert_eq!(range(&open(&worker, 1000)), source("request1"));
    assert_eq!(past.reads(), before);

    // A line that only the index holds belongs to no run, so nobody can have seen it here.
    let said = block(view.lines(&owner(), &[Ref::from(&source("request1"))], 0)).unwrap();
    assert_eq!(said[0].text, text);
    let (worker, view) = engine(&f, elsewhere);
    let mark = block(view.mark(&owner())).unwrap();
    assert!(block(view.supplement(&owner(), mark, &said, &[])).unwrap());
    assert_eq!(range(&open(&worker, 1000)), record(2));
}

#[test]
fn only_a_standing_run_of_this_workspace_makes_a_change_old() {
    use crate::mind::workspace::{Workspace, WorkspaceScope, Workspaces};
    struct Origins;
    impl Workspaces for Origins {
        fn of<'a>(
            &'a self,
            _: &'a Owner,
            lines: &'a [String],
        ) -> BoxFuture<'a, Result<Vec<Option<Workspace>>, Unsure>> {
            let of = |id: &String| Workspace::from_id(if id == "away" { "there" } else { "here" });
            Box::pin(std::future::ready(Ok(lines.iter().map(of).collect())))
        }
    }
    let changed = |scoped: bool, later: &str, withdrawn: bool| {
        let f = setup_with(Kind::Fact, |claim| claim.always = false);
        // Learned at 30, between the two runs.
        assert_eq!(f.correct(), Ok(2));
        let past = Runs::new(vec![
            (f.journal.0.clone(), 20),
            (run("later", later, "Hello."), 40),
        ]);
        let mut worker = engine(&f, past.clone()).0;
        if scoped {
            let here = Workspace::from_id("here").unwrap();
            worker = worker.with_workspace(WorkspaceScope::new(here, Arc::new(Origins)));
        }
        if withdrawn {
            f.seat.withdraw(later);
        }
        let before = past.reads();
        let notes = open(&worker, 1000);
        assert_eq!(past.reads(), before);
        if let [note] = notes.as_slice() {
            assert!(note.text.contains("서울"), "{}", note.text);
        }
        !notes.is_empty()
    };
    for scoped in [false, true] {
        assert!(!changed(scoped, "chat", false));
        assert!(changed(scoped, "chat", true));
    }
    assert!(!changed(false, "away", false));
    assert!(changed(true, "away", false));
}

#[test]
fn a_restricted_claim_on_the_same_line_does_not_move_a_quote() {
    let text = "Use metric units for project 001.";
    for line in [text.to_owned(), format!("{text} Ben must not hear it.")] {
        let f = requests(1, |_, _| {});
        let mut private = f.list().claims.remove(0).claim;
        assert_eq!(private.text, text);
        private.holder = "Ben".into();
        private.visibility = Visibility::Private;
        private.text = "Ben is left out.".into();
        private.evidence[0].end = line.len().try_into().unwrap();
        let proposal = Proposal {
            kind: kind::CLAIM.into(),
            at: At(600),
            made_from: private.rests_on(),
            body: Json(json!(private).to_string()),
        };
        write(&*f.seat, "private", vec![proposal]);
        let past = Runs::new(vec![(run("asked", "request1", &line), 20)]);
        let (worker, view) = engine(&f, past);
        // The index keeps the restricted words back, never the ones a shown claim quotes.
        let said = block(view.lines(&owner(), &[Ref::from(&source("request1"))], 0)).unwrap();
        assert_eq!(said[0].text.trim_end(), text);
        let notes = open(&worker, 1000);
        let range = body(&notes)["moirai_ranges"][0].clone();
        let index = usize::try_from(range[0].as_u64().unwrap()).unwrap();
        assert_eq!(notes[0].from[index], source("request1"));
        assert_eq!((&range[1], &range[2]), (&json!(0), &json!(text.len())));
        assert!(!notes[0].text.contains("Ben"));
    }
}
