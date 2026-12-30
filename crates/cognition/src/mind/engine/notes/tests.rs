// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    claim::{Claim, Kind, Moment},
    ports::{Batch, Kept, Mark, Said, View},
    recall::{MemoryView, Ranking},
};
use psys_outlets::{
    At,
    commit::{Record, StepKey},
};
use std::task::{Context, Poll, Wake, Waker};

fn run<F: Future>(future: F) -> F::Output {
    struct Signal(std::thread::Thread);
    impl Wake for Signal {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Signal(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        assert!(Instant::now() < deadline);
        std::thread::park_timeout(deadline.saturating_duration_since(Instant::now()));
    }
}

fn owner() -> Owner {
    Owner::new("desk", "Zev", "Vexa").unwrap()
}

fn line(place: u64, text: &str) -> Said {
    Said {
        of: None,
        source: Ref {
            id: format!("line-{place}"),
            revision: 2,
        },
        session: "here".into(),
        place,
        speaker: "Zev".into(),
        person: false,
        at: Moment(5),
        utc_offset_min: None,
        text: text.into(),
    }
}

fn view(lines: Vec<Said>) -> MemoryView {
    let view = MemoryView::default();
    let batch = Batch {
        said: lines.into_iter().map(|l| (l, vec![])).collect(),
        upto: Mark {
            record: 1,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    run(view.apply(&owner(), &batch)).unwrap();
    view
}

fn search(sessions: &Sessions, view: &MemoryView) -> Option<(Note, Vec<Quote>)> {
    let owner = owner();
    let visible = sessions.snapshot(&(owner.clone(), "here".into()));
    let mut query = Query::new(&owner, "orchid", Moment(6));
    query.given = &visible;
    run(sessions.recall(
        view,
        query,
        Instant::now() + Duration::from_millis(1500),
        &mut None,
        &mut vec![],
    ))
    .unwrap()
}

#[test]
fn replay_excludes_only_retained_bytes_and_compaction_refills_from_the_same_session() {
    let key = (owner(), "here".to_owned());
    let first = line(1, "orchid 水");
    let second = line(2, &first.text);
    let prefix = Quote {
        line: first.source.clone(),
        start: 0,
        end: 7,
    };
    let mut old = Quote {
        line: second.source.clone(),
        start: 0,
        end: 10,
    };
    old.line.revision = 1;
    let view = view(vec![first, second]);
    let sessions = Sessions::default();
    sessions.replace(key.clone(), &[], &[prefix.clone(), old]);
    let (note, delivered) = search(&sessions, &view).unwrap();
    assert_eq!(note.text.matches("orchid").count(), 1);
    assert_eq!(note.text.matches('水').count(), 2);
    assert_eq!(delivered.len(), 2);

    let resumed = Sessions::default();
    resumed.replace(
        key.clone(),
        std::slice::from_ref(&note),
        std::slice::from_ref(&prefix),
    );
    assert!(search(&resumed, &view).is_none());
    resumed.replace(key.clone(), &[note], &[]);
    assert_eq!(search(&resumed, &view).unwrap().1, [prefix]);
    resumed.replace(key, &[], &[]);
    assert_eq!(
        search(&resumed, &view)
            .unwrap()
            .0
            .text
            .matches("orchid 水")
            .count(),
        2
    );
}

#[test]
fn metadata_fits_with_unicode_and_dropped_entries_are_eligible_next_time() {
    let text = format!("orchid {}", "花".repeat(300));
    let view = view((1..=100).map(|n| line(n, &text)).collect());
    let sessions = Sessions::default();
    let (note, delivered) = search(&sessions, &view).unwrap();
    assert!((31_000..=Heard::MAX_CHARS).contains(&note.text.chars().count()));
    assert_eq!(note.text.matches("orchid").count(), delivered.len());
    assert_eq!(note.from.len(), delivered.len());
    sessions.replace((owner(), "here".into()), &[note], &[]);
    let (_, next) = search(&sessions, &view).unwrap();
    assert_eq!(next.len() + delivered.len(), 100);
    assert!(next.iter().all(|q| !delivered.contains(q)));
}

#[test]
fn search_fits_the_remaining_budget_after_editable_facts_including_provenance() {
    let owner = owner();
    let view = view((1..=80).map(|n| line(n, "orchid 水")).collect());
    let mut query = Query::new(&owner, "orchid", Moment(6));
    query.chars = 1024;
    let sessions = Sessions::default();
    let (note, delivered) = run(sessions.recall(
        &view,
        query,
        Instant::now() + Duration::from_millis(1500),
        &mut None,
        &mut vec![],
    ))
    .unwrap()
    .unwrap();
    assert!(note.text.chars().count() <= 1024);
    assert_eq!(note.text.matches("orchid 水").count(), delivered.len());
    assert!(!delivered.is_empty());
}

struct Guard(Result<Vec<SourceRef>, Unsure>);
impl Withdrawals for Guard {
    fn fallen<'a>(&'a self, _: &'a [SourceRef]) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Box::pin(async { self.0.clone() })
    }
}

#[test]
fn final_withdrawal_uncertainty_cancellation_and_concurrent_restore_consume_nothing() {
    let sessions = Sessions::default();
    let key = (owner(), "here".to_owned());
    let view = view(vec![line(1, "orchid")]);
    let answer = search(&sessions, &view).unwrap();
    let visible = sessions.snapshot(&key);
    let cx = Cx {
        now: At(1),
        utc_offset_min: None,
        deadline: At(1000),
        cancel: Default::default(),
    };
    let publish = |guard: Guard| {
        run(sessions.publish(
            (key.clone(), visible.clone()),
            answer.clone(),
            (&guard, &view),
            &cx,
            Instant::now() + Duration::from_secs(1),
        ))
    };
    assert!(publish(Guard(Ok(answer.0.from.clone()))).is_err());
    assert!(publish(Guard(Err(Unsure("offline".into())))).is_err());
    assert_eq!(search(&sessions, &view).unwrap(), answer);
    assert_eq!(
        publish(Guard(Ok(vec![]))).unwrap().unwrap(),
        std::slice::from_ref(&answer.0)
    );
    assert!(search(&sessions, &view).is_none());
    let visible = sessions.snapshot(&key);
    sessions.replace(key.clone(), &[], &[]);
    assert!(
        run(sessions.publish(
            (key.clone(), visible),
            answer.clone(),
            (&Guard(Ok(vec![])), &view),
            &cx,
            Instant::now() + Duration::from_secs(1)
        ))
        .unwrap()
        .unwrap()
        .is_empty()
    );
    cx.cancel.cancel();
    assert!(
        run(sessions.publish(
            (key.clone(), sessions.snapshot(&key)),
            answer.clone(),
            (&Guard(Ok(vec![])), &view),
            &cx,
            Instant::now() + Duration::from_secs(1)
        ))
        .unwrap()
        .unwrap()
        .is_empty()
    );
    assert_eq!(search(&sessions, &view).unwrap(), answer);
}

fn opening_row(original: &Said, kind: Kind, learned_at: Moment) -> (Kept, Record) {
    let claim = Claim {
        confidence: None,
        visibility: Default::default(),
        layer: Default::default(),
        revision_state: None,
        kind,
        holder: "Vexa".into(),
        origin: None,
        text: "Zev may like flowers".into(),
        relation: None,
        about: vec!["Zev".into()],
        held: Default::default(),
        said_at: None,
        utc_offset_min: None,
        held_utc_offset_min: None,
        learned_at,
        fiction: false,
        always: false,
        evidence: vec![Quote {
            line: original.source.clone(),
            start: 0,
            end: 6,
        }],
        derived_from: vec![Ref::from(&record(2))],
        replaces: None,
    };
    let source = Record {
        seq: 4,
        owner: owner(),
        engine: "moirai".into(),
        key: StepKey("reading".into()),
        proposal: super::super::ledger::claim_record(&claim),
    };
    let row = Kept {
        seq: 4,
        claim,
        replaced_by: None,
        undecided: vec![],
        repeats: vec![],
    };
    (row, source)
}

#[test]
fn pre_epoch_replacement_is_new_only_after_the_last_conversation() {
    use crate::mind::{
        claim::{Standing, Verdict, Why},
        engine::kind,
    };
    use psys_outlets::{Json, commit::Proposal};

    let (row, source) = opening_row(&line(1, "orchid"), Kind::Fact, Moment(-4));
    let verdict = Verdict {
        earlier: Ref::from(&record(2)),
        later: Ref::from(&record(row.seq)),
        standing: Standing::Replaces(Why::Changed),
        boundary: None,
        learned_at: Moment(-2),
    };
    let change = Record {
        seq: 5,
        key: StepKey("comparison".into()),
        proposal: Proposal {
            kind: kind::VERDICT.into(),
            body: Json(serde_json::to_string(&verdict).unwrap()),
            at: At(0),
            made_from: verdict.rests_on(),
        },
        ..source.clone()
    };
    let ledger = [source, change];
    for (last, expected) in [(-3, true), (-2, false), (-1, false)] {
        let candidates = opening::candidates(
            (owner().agent(), owner().person()),
            Some(Moment(last)),
            std::slice::from_ref(&row),
            &ledger,
            Moment(1),
        )
        .unwrap();
        let selection = opening::select(
            candidates,
            &HashMap::new(),
            &[],
            Heard::MAX_CHARS,
            Moment(1),
        )
        .unwrap();
        assert_eq!(
            selection.note.is_some(),
            expected,
            "last conversation at {last}"
        );
    }
}

#[test]
fn opening_keeps_record_and_support_without_hiding_the_paraphrased_line() {
    let original = line(1, "orchid");
    let (row, source) = opening_row(&original, Kind::Reading, Moment(6));
    let (rows, ledger) = ([row], [source]);
    let who = (owner().agent().to_owned(), owner().person().to_owned());
    let candidates =
        opening::candidates((&who.0, &who.1), None, &rows, &ledger, Moment(7)).unwrap();
    let (note, _) = opening::select(
        candidates,
        &HashMap::new(),
        &[],
        Heard::MAX_CHARS,
        Moment(7),
    )
    .unwrap()
    .note
    .unwrap();
    assert_eq!(
        note.from,
        [SourceRef::from(&original.source), record(2), record(4)]
    );
    let sessions = Sessions::default();
    sessions.replace((owner(), "here".into()), &[note], &[]);
    assert_eq!(
        search(&sessions, &view(vec![original]))
            .unwrap()
            .0
            .text
            .matches("orchid")
            .count(),
        1
    );
}

#[test]
fn path_failures_and_lateness_accumulate_separately_from_judge() {
    let mut counts = PathCounts::default();
    let ranking = Ranking {
        paths: [
            (Path::Meaning, Status::Late),
            (Path::Words, Status::Complete),
            (Path::Time, Status::Failed("offline".into())),
        ]
        .into(),
        judge: Some(Status::Late),
        hits: vec![],
    };
    counts.observe(&ranking);
    counts.observe(&ranking);
    assert_eq!((counts.late, counts.failed, counts.judge_late), (2, 2, 2));
    assert_eq!(counts.failed_by_path, [(Path::Time, 2)].into());
    assert_eq!(counts.late_by_path, [(Path::Meaning, 2)].into());
}

#[test]
fn a_late_note_that_needs_a_smaller_selection_is_still_returned() {
    use crate::mind::{
        clock,
        ports::{Judge, PortError},
    };
    struct Cold;
    impl Judge for Cold {
        fn score<'a>(
            &'a self,
            _: &'a str,
            texts: &'a [String],
            _: &'a psys_outlets::Cancel,
        ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
            clock::advance(Duration::from_millis(1_522));
            Box::pin(async move { Ok(vec![1.; texts.len()]) })
        }
    }
    let _clock = clock::freeze();
    let owner = owner();
    let view = view((1..=80).map(|n| line(n, "orchid 水")).collect());
    let mut query = Query::new(&owner, "orchid", Moment(6));
    // The ranges added for provenance push the first selection over this.
    query.chars = 1024;
    query.judge = Some(&Cold);
    let (note, delivered) = run(Sessions::default().recall(
        &view,
        query,
        clock::now() + Duration::from_millis(1_500),
        &mut None,
        &mut vec![],
    ))
    .unwrap()
    .unwrap();
    assert!(note.text.chars().count() <= 1024);
    assert_eq!(note.text.matches("orchid 水").count(), delivered.len());
}
