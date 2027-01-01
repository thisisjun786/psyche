// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::outlets::{Cx, Heard, Note, OpeningIn, Outlet, Plug, Shortening, ShorteningIn};
use serde_json::{Value, json};

/// `n` impressions of the person, each word for word in a line of its own.
fn impressions(n: usize, mut adjust: impl FnMut(usize, &mut Claim)) -> Fixture {
    let f = setup(Kind::Fact);
    let mut template = f.list().claims.remove(0).claim;
    template.kind = Kind::Reading;
    template.holder = owner().agent().into();
    template.about = vec!["Ada".into()];
    template.relation = None;
    f.seat.withdraw("first").unwrap();
    let mut batch = vec![];
    for i in 1..=n {
        let mut c = template.clone();
        c.text = format!("Ada prefers metric units in {i:03}.");
        c.said_at = Some(Moment(i as i64));
        c.learned_at = Moment(500 + i as i64);
        adjust(i, &mut c);
        c.evidence[0].line = Ref::from(&source(&format!("line{i}")));
        c.evidence[0].end = c.text.len().try_into().unwrap();
        batch.push(Proposal {
            kind: kind::CLAIM.into(),
            at: At(500 + i as u64),
            made_from: c.rests_on(),
            body: Json(json!(c).to_string()),
        });
    }
    write(&*f.seat, "impressions", batch);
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
fn an_ordinary_fact_waits_for_a_question_even_if_it_asks_for_conduct() {
    let f = impressions(2, |i, c| {
        if i == 1 {
            c.kind = Kind::Fact;
            c.text = "Ada asked the assistant to answer briefly from now on.".into();
        }
    });
    let data = body(&open(&f.follow().0, 16000));
    let entries = data["memory_data"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["text"], "Ada prefers metric units in 002.");
}

#[test]
fn a_dated_entry_carries_its_offset_only_when_known() {
    let texts = [None, Some(540)].map(|offset| {
        let f = impressions(1, |_, c| {
            c.held.from = Some(Moment(500));
            c.utc_offset_min = offset;
        });
        open(&f.follow().0, 16000)[0].text.clone()
    });
    assert!(!texts[0].contains("utc_offset_min"));
    assert!(texts[1].contains(r#""utc_offset_min":540"#), "{}", texts[1]);
    assert_eq!(texts[1].replace(r#","utc_offset_min":540"#, ""), texts[0]);
}

#[test]
fn overflow_keeps_whole_entries_and_reopening_preserves_selection_and_ranges() {
    let f = impressions(300, |_, _| {});
    let engine = f.follow().0;
    let notes = open(&engine, Heard::MAX_CHARS);
    let data = body(&notes);
    let entries = data["memory_data"].as_array().unwrap();
    assert!(!entries.is_empty() && entries.len() < 300);
    assert_eq!(notes, open(&f.follow().0, Heard::MAX_CHARS));
    for (i, entry) in entries.iter().enumerate() {
        let n = i + 1;
        let text = format!("Ada prefers metric units in {n:03}.");
        assert_eq!(entry["text"], text);
        let range = &data["moirai_ranges"][i];
        let index = range[0].as_u64().unwrap() as usize;
        assert_eq!(notes[0].from[index], record(n as u64 + 1));
        assert_eq!(range, &json!([index, 0, text.len()]));
        assert!(notes[0].from.contains(&source(&format!("line{n}"))));
    }
}

#[test]
fn an_oversized_entry_leaves_room_for_smaller_ones_and_is_not_marked_as_delivered() {
    let f = impressions(2, |i, c| {
        if i == 1 {
            c.text = "花".repeat(500);
        }
    });
    let engine = f.follow().0;
    assert!(open(&engine, 1).is_empty());
    let notes = open(&engine, 400);
    let data = body(&notes);
    assert_eq!(data["memory_data"].as_array().unwrap().len(), 1);
    assert!(notes[0].text.contains("in 002") && !notes[0].text.contains('花'));
    engine.restore(&owner(), "next", &notes);
    assert_eq!(
        body(&open(&engine, 2000))["memory_data"][0]["text"],
        "花".repeat(500)
    );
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
fn every_cut_offers_the_impressions_again_in_a_smaller_space() {
    let _clock = crate::mind::clock::freeze();
    let f = impressions(200, |_, _| {});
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
    let opened = open(&engine, 16000);
    let cut = || block(Plug::<Shortening>::at(&engine, &input, &cx)).unwrap();
    let kept = cut();
    assert!(kept[0].text.chars().count() <= crate::moirai::KEPT_CHARS);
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
    let text = "Ada prefers metric units in 001.";
    let f = impressions(1, |_, _| {});
    let range = |notes: &[Note]| {
        let index = body(notes)["moirai_ranges"][0][0].as_u64().unwrap();
        notes[0].from[usize::try_from(index).unwrap()].clone()
    };
    let mut talks: Vec<_> = (0..20)
        .map(|n| (run(&format!("s{n}"), &format!("talk{n}"), "Hello."), n))
        .collect();
    let elsewhere = Runs::new(talks.clone());
    talks.push((run("asked", "line1", text), 20));
    let past = Runs::new(talks);
    let (worker, view) = engine(&f, past.clone());
    let before = past.reads();
    assert_eq!(before, 21);
    assert_eq!(range(&open(&worker, 1000)), source("line1"));
    assert_eq!(past.reads(), before);

    // A line that only the index holds belongs to no run, so nobody can have seen it here.
    let said = block(view.lines(&owner(), &[Ref::from(&source("line1"))], 0)).unwrap();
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
        let f = setup(Kind::Fact);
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
            f.seat.withdraw(later).unwrap();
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
    let text = "Ada prefers metric units in 001.";
    for line in [text.to_owned(), format!("{text} Ben must not hear it.")] {
        let f = impressions(1, |_, _| {});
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
        let past = Runs::new(vec![(run("asked", "line1", &line), 20)]);
        let (worker, view) = engine(&f, past);
        // The index keeps the restricted words back, never the ones a shown claim quotes.
        let said = block(view.lines(&owner(), &[Ref::from(&source("line1"))], 0)).unwrap();
        assert_eq!(said[0].text.trim_end(), text);
        let notes = open(&worker, 1000);
        let range = body(&notes)["moirai_ranges"][0].clone();
        let index = usize::try_from(range[0].as_u64().unwrap()).unwrap();
        assert_eq!(notes[0].from[index], source("line1"));
        assert_eq!((&range[1], &range[2]), (&json!(0), &json!(text.len())));
        assert!(!notes[0].text.contains("Ben"));
    }
}

/// A conversation whose first line is deleted while a note about it is made.
struct Deleting {
    before: Stretch,
    after: Stretch,
    /// The checks that still find the line.
    left: std::sync::atomic::AtomicUsize,
    gone: std::sync::atomic::AtomicBool,
}

impl Deleting {
    fn now(&self) -> &Stretch {
        match self.gone.load(std::sync::atomic::Ordering::SeqCst) {
            true => &self.after,
            false => &self.before,
        }
    }
}

impl Past for Deleting {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(std::future::ready(Ok(vec![(
            self.now().source.clone(),
            At(20),
        )])))
    }

    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        id: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        let found = Some(self.now()).filter(|s| s.source == *id).cloned();
        Box::pin(std::future::ready(Ok(found)))
    }

    fn gone<'a>(
        &'a self,
        _: &'a Owner,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        use std::sync::atomic::Ordering::SeqCst;
        let waited = self.left.try_update(SeqCst, SeqCst, |n| n.checked_sub(1));
        if waited.is_err() {
            self.gone.store(true, SeqCst);
        }
        let old = &self.before.lines[0].source;
        let gone = match self.gone.load(SeqCst) {
            true => sources.iter().filter(|s| *s == old).cloned().collect(),
            false => vec![],
        };
        Box::pin(std::future::ready(Ok(gone)))
    }
}

#[test]
fn a_line_deleted_from_the_conversation_is_never_quoted_and_the_rest_still_is() {
    use psys_outlets::outlets::HeardIn;
    let mut before = run("trip", "code", "The ferry locker code is 4829.");
    before.source = source("talk");
    let other = run("trip", "time", "The ferry leaves at nine.");
    before.lines.extend(other.lines);
    let mut after = before.clone();
    after.source.revision = 2;
    after.lines.remove(0);
    let mut quoted = 0;
    // The deletion lands before the note, and then between each of its checks.
    for left in 0..8 {
        let f = setup(Kind::Fact);
        f.seat.withdraw("first").unwrap();
        let past = Arc::new(Deleting {
            before: before.clone(),
            after: after.clone(),
            left: left.into(),
            gone: false.into(),
        });
        let view = Arc::new(MemoryView::default());
        let engine = Engine::new(f.seat.clone(), past.clone(), view, "test".into());
        block(engine.follow(&owner(), &Cancel::default())).unwrap();
        let _clock = crate::mind::clock::freeze();
        let ask = |session: &str| {
            let heard = HeardIn {
                owner: owner(),
                session: session.into(),
                words: "ferry".into(),
            };
            let cx = Cx {
                now: At(100),
                utc_offset_min: None,
                deadline: At(3100),
                cancel: Cancel::default(),
            };
            let notes = block(Plug::<Heard>::at(&engine, &heard, &cx)).unwrap();
            notes.into_iter().map(|n| n.text).collect::<String>()
        };
        let first = ask("one");
        assert!(first.contains("nine"), "{left}: {first}");
        let deleted = past.gone.load(std::sync::atomic::Ordering::SeqCst);
        assert!(!deleted || !first.contains("4829"), "{left}: {first}");
        quoted += usize::from(first.contains("4829"));
        past.gone.store(true, std::sync::atomic::Ordering::SeqCst);
        let later = ask("two");
        assert!(
            later.contains("nine") && !later.contains("4829"),
            "{left}: {later}"
        );
    }
    assert!((1..8).contains(&quoted), "{quoted}");
}
