// SPDX-License-Identifier: AGPL-3.0-only

use super::{Moirai, Recall, seat::Seat};
use psys_outlets::{
    At, BoxFuture, Cancel, Json, Owner,
    commit::{
        Claim, Claimed, Commit, Committed, Proposal, Record, RecordReader, Refusal, Step, StepKey,
        Unsure,
    },
    outlets::{
        Cx, Heard, HeardIn, Note, Opening, OpeningIn, Plug, Seen, Shortening, ShorteningIn,
        SourceRef,
    },
    past::{By, Line, Past, Stretch, What},
    run::{Asked, Private, Runs, Todo, Worker},
    seat_test::{self, Bench, block},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::ErrorKind,
    path::PathBuf,
    process,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Scratch {
    dir: PathBuf,
    seat: Arc<Seat>,
}

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = PathBuf::from(format!(".moirai-test-{}-{id}", process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => {
                    let seat = Arc::new(Seat::open(&dir));
                    return Self { dir, seat };
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create {dir:?}: {e}"),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Bench for Scratch {
    fn seat(&self) -> &dyn Commit {
        self.seat.as_ref()
    }

    fn reopen(&mut self) {
        self.seat = Arc::new(Seat::open(&self.dir));
    }

    fn put(&self, source: &SourceRef) {
        self.seat.put(source).unwrap();
    }

    fn withdraw(&self, id: &str) {
        self.seat.withdraw(id).unwrap();
    }
}

const DATE: &str = "2026-05-01";
const SPOKEN: At = At(1_777_593_600_000); // Midnight UTC on DATE.
const END: At = At(SPOKEN.0 + 42);
const STANDING: &str = "I prefer concise replies.";
const TOPIC: &str = "I finished the marathon.";

fn conversation() -> [(&'static str, &'static str); 2] {
    [("a", STANDING), ("b", TOPIC)]
}

fn line_ref(id: &str, revision: u64) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision,
    }
}

pub(super) fn citations(revision: u64) -> [SourceRef; 2] {
    conversation().map(|(id, _)| line_ref(id, revision))
}

fn person(source: SourceRef, text: String) -> Line {
    Line {
        utc_offset_min: None,
        source,
        of: None,
        at: SPOKEN,
        what: What::Said {
            by: By::Person,
            text,
        },
    }
}

struct Conversations(Arc<Seat>);

impl Past for Conversations {
    fn ended<'a>(
        &'a self,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async move {
            let rows = self.0.read("conversation", owner, 0, usize::MAX).await?;
            Ok(rows
                .into_iter()
                .map(|r| (r.proposal.made_from[0].clone(), r.proposal.at))
                .collect())
        })
    }

    fn stretch<'a>(
        &'a self,
        owner: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move {
            let rows = self.0.read("conversation", owner, 0, usize::MAX).await?;
            let Some(row) = rows.iter().find(|r| &r.proposal.made_from[0] == source) else {
                return Ok(None);
            };
            let lines: Vec<(String, String)> = serde_json::from_str(&row.proposal.body.0).unwrap();
            Ok(Some(Stretch {
                source: source.clone(),
                session: source.id.clone(),
                lines: lines
                    .into_iter()
                    .map(|(id, text)| person(line_ref(&id, source.revision), text))
                    .collect(),
            }))
        })
    }
}

fn claim(seat: &Seat, step: &Step) -> Claimed {
    block(seat.claim(step.clone(), At(1), 100, 3)).unwrap()
}

fn write(seat: &Seat, held: Claim, proposal: Proposal) {
    let receipt = block(seat.commit(held, vec![proposal])).unwrap();
    assert!(matches!(receipt, Committed::Written(_)), "{receipt:?}");
}

fn close(seat: &Seat, owner: &Owner, source: &SourceRef, lines: &[(&str, &str)]) {
    seat.put(source).unwrap();
    for &(id, _) in lines {
        seat.put(&line_ref(id, source.revision)).unwrap();
    }
    let step = Step {
        engine: "conversation".into(),
        owner: owner.clone(),
        key: StepKey(format!("closed/{}/{}", source.id, source.revision)),
        basis: vec![source.clone()],
        seen: None,
    };
    match claim(seat, &step) {
        Claimed::Already => {}
        Claimed::Yours(held) => write(
            seat,
            held,
            Proposal {
                kind: "closed".into(),
                at: END,
                body: Json(serde_json::to_string(lines).unwrap()),
                made_from: step.basis,
            },
        ),
        other => panic!("closing conversation: {other:?}"),
    }
}

pub(super) fn fixture(seat: Arc<Seat>) -> (Moirai, Owner, SourceRef) {
    block(seat.start("moirai")).unwrap();
    block(seat.start("conversation")).unwrap();
    let owner = Owner::new("app", "person", "agent").unwrap();
    let source = SourceRef {
        id: "first".into(),
        revision: 1,
    };
    close(&seat, &owner, &source, &conversation());
    let worker = Moirai::new(seat.clone(), "model".into(), "low".into())
        .with_past(Arc::new(Conversations(seat)));
    (worker, owner, source)
}

fn facts() -> Value {
    json!({"facts":[
        {"message":"a", "date":DATE, "quote":STANDING, "text":STANDING, "standing":true},
        {"message":"b", "date":DATE, "quote":TOPIC, "text":TOPIC, "standing":false}
    ]})
}

pub(super) fn stored() -> Value {
    let mut body = facts();
    for (i, (_, text)) in conversation().into_iter().enumerate() {
        body["facts"][i]["start"] = json!(0);
        body["facts"][i]["end"] = json!(text.len());
    }
    body
}

pub(super) fn answer(verify: bool) -> Json {
    let body = if verify {
        json!({"keep":[0,1]})
    } else {
        facts()
    };
    Json(body.to_string())
}

fn ask(worker: &Moirai, owner: &Owner) -> (Step, Private) {
    let Some(Todo::Ask(step, runs)) = block(worker.next(owner, At(1))).unwrap() else {
        panic!("expected a private run");
    };
    assert!(worker.looks().is_none());
    assert_eq!(runs, Runs::one(*runs.first.clone()));
    assert!(runs.first.looks.is_empty());
    assert_eq!(runs.first.owner, *owner);
    (step, *runs.first)
}

fn read_one(worker: &Moirai, step: &Step, run: &Private, answer: &Json) -> Proposal {
    assert!(run.looks.is_empty());
    let [proposal]: [Proposal; 1] = worker
        .read(step, &[Asked { run, answer }])
        .unwrap()
        .try_into()
        .unwrap();
    proposal
}

#[test]
fn journal_sources_stand_before_registration_but_missing_records_do_not() {
    let db = Scratch::new();
    let outside = line_ref("external", 1);
    let record = line_ref("record:9", 1);
    assert_eq!(
        block(db.seat.fallen(&[outside, record.clone()])).unwrap(),
        [record]
    );
}

fn external_step(key: &str, id: &str, revision: u64) -> Step {
    Step {
        engine: "moirai".into(),
        owner: Owner::new("app", "person", "agent").unwrap(),
        key: StepKey(key.into()),
        basis: vec![line_ref(id, revision)],
        seen: None,
    }
}

#[test]
fn claiming_a_higher_external_revision_fences_earlier_work() {
    let mut db = Scratch::new();
    block(db.seat.start("moirai")).unwrap();
    let earlier = external_step("earlier", "stretch", 2);
    let lease = hold(&db.seat, &earlier);
    db.reopen();
    assert_eq!(
        claim(&db.seat, &external_step("stale", "stretch", 1)),
        Claimed::No(Refusal::Changed)
    );
    let _new = hold(&db.seat, &external_step("next", "stretch", 3));
    let p = Proposal {
        kind: "memory".into(),
        at: END,
        body: Json("{}".into()),
        made_from: vec![],
    };
    assert_eq!(
        block(db.seat.commit(lease, vec![p])).unwrap(),
        Committed::Refused(Refusal::Changed)
    );
}

#[test]
fn commit_registers_unseen_lines_and_raises_their_revision() {
    let mut db = Scratch::new();
    block(db.seat.start("moirai")).unwrap();
    for revision in [2, 3] {
        let step = external_step(&format!("write-{revision}"), "stretch", 1);
        let p = Proposal {
            kind: "memory".into(),
            at: END,
            body: Json("{}".into()),
            made_from: vec![line_ref("line", revision)],
        };
        write(&db.seat, hold(&db.seat, &step), p);
        db.reopen();
        assert_eq!(
            claim(&db.seat, &external_step("stale", "line", revision - 1)),
            Claimed::No(Refusal::Changed)
        );
    }
}

#[test]
fn withdrawal_before_first_claim_is_permanent() {
    let mut db = Scratch::new();
    block(db.seat.start("moirai")).unwrap();
    db.withdraw("missing");
    db.reopen();
    for rev in [1, 8] {
        assert_eq!(
            claim(&db.seat, &external_step("claim", "missing", rev)),
            Claimed::No(Refusal::Withdrawn)
        );
    }
    assert_eq!(
        claim(&db.seat, &external_step("record", "record:99", 1)),
        Claimed::No(Refusal::Withdrawn)
    );
}

#[test]
fn a_host_can_supply_closed_messages_without_a_conversation_store() {
    struct Host(Owner, SourceRef);
    impl Past for Host {
        fn ended<'a>(
            &'a self,
            owner: &'a Owner,
        ) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
            Box::pin(async move {
                assert_eq!(&self.0, owner);
                Ok(vec![(self.1.clone(), END)])
            })
        }
        fn stretch<'a>(
            &'a self,
            owner: &'a Owner,
            source: &'a SourceRef,
        ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
            Box::pin(async move {
                assert_eq!(&self.0, owner);
                assert_eq!(&self.1, source);
                Ok(Some(Stretch {
                    source: source.clone(),
                    session: "host".into(),
                    lines: vec![person(line_ref("a", source.revision), STANDING.into())],
                }))
            })
        }
    }
    let db = Scratch::new();
    let owner = Owner::new("other-product", "person", "agent").unwrap();
    let source = second_source();
    let cited = [line_ref("a", source.revision)];
    block(db.seat.start("moirai")).unwrap();
    let worker = Moirai::new(db.seat.clone(), "model".into(), "low".into())
        .with_past(Arc::new(Host(owner.clone(), source.clone())));
    for reply in [answer(false), Json(json!({"keep":[0]}).to_string())] {
        let (step, run) = ask(&worker, &owner);
        let held = hold(&db.seat, &step);
        let proposal = read_one(&worker, &step, &run, &reply);
        assert_eq!(step.basis, [source.clone(), cited[0].clone()]);
        assert_eq!(proposal.at, END);
        assert_eq!(proposal.made_from, cited);
        assert_eq!(
            parse(&proposal.body.0),
            json!({"facts":[stored()["facts"][0]]})
        );
        write(&db.seat, held, proposal);
    }
    assert!(block(worker.next(&owner, At(99))).unwrap().is_none());
    check_note(
        &opening(&Recall::new(db.seat.clone()), &owner, &context()),
        &cited,
        memory_seq(&db.seat, &owner),
        &[0],
    );
}

fn hold(seat: &Seat, step: &Step) -> Claim {
    match claim(seat, step) {
        Claimed::Yours(held) => held,
        other => panic!("claiming {step:?}: {other:?}"),
    }
}

fn run(seat: &Seat, worker: &Moirai, owner: &Owner, verify: bool) -> Step {
    let (step, asked) = ask(worker, owner);
    let held = hold(seat, &step);
    let proposal = read_one(worker, &step, &asked, &answer(verify));
    assert_eq!(proposal.kind, if verify { "memory" } else { "draft" });
    assert_eq!(proposal.made_from, citations(step.basis[0].revision));
    assert_eq!(parse(&proposal.body.0), stored());
    write(seat, held, proposal);
    step
}

fn verified(seat: Arc<Seat>) -> (Moirai, Owner, SourceRef) {
    let (worker, owner, source) = fixture(seat.clone());
    run(&seat, &worker, &owner, false);
    run(&seat, &worker, &owner, true);
    (worker, owner, source)
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn context() -> Cx {
    Cx {
        utc_offset_min: None,
        now: At(1),
        deadline: At(100),
        cancel: Cancel::default(),
    }
}

fn opening(recall: &Recall, owner: &Owner, cx: &Cx) -> Vec<Note> {
    let input = OpeningIn {
        owner: owner.clone(),
        session: "session".into(),
    };
    block(Plug::<Opening>::at(recall, &input, cx)).unwrap()
}

fn heard(recall: &Recall, owner: &Owner, cx: &Cx) -> Vec<Note> {
    let input = HeardIn {
        owner: owner.clone(),
        session: "session".into(),
        words: "Concise, MARATHON?".into(),
    };
    block(Plug::<Heard>::at(recall, &input, cx)).unwrap()
}

fn memory_seq(seat: &Seat, owner: &Owner) -> u64 {
    let rows = block(seat.read("moirai", owner, 0, 10)).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].proposal.kind, "memory");
    rows[1].seq
}

fn check_note(notes: &[Note], cited: &[SourceRef], seq: u64, positions: &[usize]) {
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].seen, Seen::ModelOnly);
    let mut sources = cited.to_vec();
    sources.push(line_ref(&format!("record:{seq}"), 1));
    assert_eq!(notes[0].from, sources);
    let body = stored();
    let expected: Vec<_> = positions.iter().map(|&i| &body["facts"][i]).collect();
    let ids: Vec<_> = positions.iter().map(|&i| (seq, i)).collect();
    assert_eq!(
        parse(&notes[0].text),
        json!({"kind":"moirai", "facts":expected, "ids":ids})
    );
}

fn silent(recall: &Recall, owner: &Owner, cx: &Cx) {
    assert!(opening(recall, owner, cx).is_empty());
    assert!(heard(recall, owner, cx).is_empty());
}

#[test]
fn only_verified_facts_survive_as_recallable_memory() {
    let mut db = Scratch::new();
    let (worker, owner, source) = fixture(db.seat.clone());
    let unconnected = Moirai::new(db.seat.clone(), "model".into(), "low".into());
    assert!(block(unconnected.next(&owner, At(1))).unwrap().is_none());
    let draw = run(&db.seat, &worker, &owner, false);
    assert_eq!(draw.basis, guarded(source.clone()));
    silent(&Recall::new(db.seat.clone()), &owner, &context());

    db.reopen();
    let (worker, owner, _) = fixture(db.seat.clone());
    let verify = run(&db.seat, &worker, &owner, true);
    assert_ne!(draw.key, verify.key);
    db.reopen();
    let (worker, owner, _) = fixture(db.seat.clone());
    assert!(block(worker.next(&owner, At(2))).unwrap().is_none());
    assert_eq!(claim(&db.seat, &draw), Claimed::Already);
    assert_eq!(claim(&db.seat, &verify), Claimed::Already);
    let rows = block(db.seat.read("moirai", &owner, 0, 10)).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].key, draw.key);
    assert_eq!(rows[1].key, verify.key);
    let recall = Recall::new(db.seat.clone());
    check_note(
        &heard(&recall, &owner, &context()),
        &citations(source.revision),
        rows[1].seq,
        &[0, 1],
    );
}

#[test]
fn opening_and_heard_share_the_retained_notes() {
    let db = Scratch::new();
    let (_, owner, source) = verified(db.seat.clone());
    let recall = Recall::new(db.seat.clone());
    let cx = context();
    let mut retained = opening(&recall, &owner, &cx);
    let seq = memory_seq(&db.seat, &owner);
    let cited = citations(source.revision);
    check_note(&retained, &cited, seq, &[0]);
    assert!(opening(&recall, &owner, &cx).is_empty());
    let topical = heard(&recall.clone(), &owner, &cx);
    check_note(&topical, &cited, seq, &[1]);
    silent(&recall, &owner, &cx);

    let resumed = Recall::new(db.seat.clone());
    resumed.restore(&owner, "session", &retained);
    assert!(opening(&resumed, &owner, &cx).is_empty());
    assert_eq!(heard(&resumed, &owner, &cx), topical);
    retained.extend(topical);
    let replay = Recall::new(db.seat.clone());
    replay.restore(&owner, "session", &retained);
    silent(&replay, &owner, &cx);
    replay.restore(&owner, "session", &[]);
    assert_eq!(opening(&replay, &owner, &cx), retained[..1]);
}

#[test]
fn a_cut_offers_the_standing_facts_again_until_they_are_withdrawn() {
    let db = Scratch::new();
    let (_, owner, _) = verified(db.seat.clone());
    let recall = Recall::new(db.seat.clone());
    let cx = context();
    let opened = opening(&recall, &owner, &cx);
    let topical = heard(&recall, &owner, &cx);
    let input = ShorteningIn {
        owner: owner.clone(),
        session: "session".into(),
    };
    let cut = || block(Plug::<Shortening>::at(&recall, &input, &cx)).unwrap();
    for _ in 0..2 {
        // The passing fact stays out, however often the history is cut.
        let kept = cut();
        assert_eq!(kept, opened);
        // The host passes on what stands beside the summary.
        recall.restore(&owner, "session", &kept);
        assert_eq!(heard(&recall, &owner, &cx), topical);
    }
    db.withdraw("a");
    assert!(cut().is_empty());
}

#[test]
fn cancellation_does_not_consume_notes() {
    let db = Scratch::new();
    let (_, owner, source) = verified(db.seat.clone());
    let recall = Recall::new(db.seat.clone());
    let cancelled = context();
    cancelled.cancel.cancel();
    silent(&recall, &owner, &cancelled);
    check_note(
        &heard(&recall, &owner, &context()),
        &citations(source.revision),
        memory_seq(&db.seat, &owner),
        &[0, 1],
    );
}

#[test]
fn another_agent_cannot_read_or_consume_the_owners_notes() {
    let db = Scratch::new();
    let (_, owner, source) = verified(db.seat.clone());
    let seq = memory_seq(&db.seat, &owner);
    let recall = Recall::new(db.seat.clone());
    let cx = context();
    let other = Owner::new(owner.product(), owner.person(), "different").unwrap();

    silent(&recall, &other, &cx);
    let cited = citations(source.revision);
    check_note(&opening(&recall, &owner, &cx), &cited, seq, &[0]);
    silent(&recall, &other, &cx);
    check_note(&heard(&recall, &owner, &cx), &cited, seq, &[1]);
    silent(&recall, &other, &cx);
    silent(&recall, &owner, &cx);
}

#[test]
fn owners_with_the_same_session_do_not_share_facts_or_deduplication() {
    let db = Scratch::new();
    let (worker, owner, source) = verified(db.seat.clone());
    let other = Owner::new(owner.product(), "other", owner.agent()).unwrap();
    let recall = Recall::new(db.seat.clone());
    let cx = context();
    assert!(block(worker.next(&other, At(1))).unwrap().is_none());
    silent(&recall, &other, &cx);
    let first = opening(&recall, &owner, &cx);
    check_note(
        &first,
        &citations(source.revision),
        memory_seq(&db.seat, &owner),
        &[0],
    );
    let second = second_source();
    close(&db.seat, &other, &second, &conversation());
    run(&db.seat, &worker, &other, false);
    run(&db.seat, &worker, &other, true);
    check_note(
        &opening(&recall, &other, &cx),
        &citations(second.revision),
        memory_seq(&db.seat, &other),
        &[0],
    );
}

fn second_source() -> SourceRef {
    SourceRef {
        id: "second".into(),
        revision: 1,
    }
}

fn withdraw_conversation(db: &Scratch, source: &SourceRef) {
    for line in citations(source.revision) {
        db.withdraw(&line.id);
    }
    db.withdraw(&source.id);
}

#[test]
fn withdrawal_hides_pending_and_verified_work() {
    for completed in 0..=2 {
        let db = Scratch::new();
        let (worker, owner, source) = fixture(db.seat.clone());
        for stage in 0..completed {
            run(&db.seat, &worker, &owner, stage == 1);
        }
        let recall = Recall::new(db.seat.clone());
        withdraw_conversation(&db, &source);
        assert!(block(worker.next(&owner, At(2))).unwrap().is_none());
        silent(&recall, &owner, &context());
        let done = block(db.seat.done("moirai", &owner, 0, 10)).unwrap();
        assert_eq!(done.len(), completed);
    }
}

#[test]
fn changed_revision_refuses_old_verification_and_starts_a_new_draw() {
    let db = Scratch::new();
    let (worker, owner, mut source) = fixture(db.seat.clone());
    let draw = run(&db.seat, &worker, &owner, false);
    let (step, asked) = ask(&worker, &owner);
    let held = hold(&db.seat, &step);
    let proposal = read_one(&worker, &step, &asked, &answer(true));
    source.revision += 1;
    close(&db.seat, &owner, &source, &conversation());
    assert_eq!(
        block(db.seat.commit(held, vec![proposal])).unwrap(),
        Committed::Refused(Refusal::Changed)
    );
    let replacement = run(&db.seat, &worker, &owner, false);
    assert_ne!(draw.key, replacement.key);
    assert_eq!(replacement.basis, guarded(source));
}

#[test]
fn withdrawal_in_flight_blocks_both_stages() {
    for verify in [false, true] {
        let db = Scratch::new();
        let (worker, owner, source) = fixture(db.seat.clone());
        if verify {
            run(&db.seat, &worker, &owner, false);
        }
        let (step, asked) = ask(&worker, &owner);
        let held = hold(&db.seat, &step);
        withdraw_conversation(&db, &source);
        let proposal = read_one(&worker, &step, &asked, &answer(verify));
        assert_eq!(
            block(db.seat.commit(held, vec![proposal])).unwrap(),
            Committed::Refused(Refusal::Withdrawn)
        );
        assert!(block(worker.next(&owner, At(2))).unwrap().is_none());
        silent(&Recall::new(db.seat.clone()), &owner, &context());
    }
}

#[test]
fn restarting_fences_the_old_claim() {
    let db = Scratch::new();
    let (worker, owner, _) = fixture(db.seat.clone());
    let (step, asked) = ask(&worker, &owner);
    let held = hold(&db.seat, &step);
    let proposal = read_one(&worker, &step, &asked, &answer(false));
    block(db.seat.stop(worker.name())).unwrap();
    assert_eq!(claim(&db.seat, &step), Claimed::No(Refusal::Stopped));
    block(db.seat.start(worker.name())).unwrap();
    assert_eq!(
        block(db.seat.commit(held, vec![proposal])).unwrap(),
        Committed::Refused(Refusal::Stopped)
    );
    assert_eq!(run(&db.seat, &worker, &owner, false), step);
}

#[test]
fn release_allows_immediate_retry_without_using_up_attempts() {
    let db = Scratch::new();
    let (worker, owner, _) = fixture(db.seat.clone());
    let (step, _) = ask(&worker, &owner);
    for _ in 0..4 {
        let held = hold(&db.seat, &step);
        block(db.seat.release(held)).unwrap();
    }
    assert_eq!(run(&db.seat, &worker, &owner, false), step);
}

#[test]
fn empty_answer_advances_to_the_next_source() {
    for verify in [false, true] {
        let db = Scratch::new();
        let (worker, owner, _) = fixture(db.seat.clone());
        let second = second_source();
        close(&db.seat, &owner, &second, &conversation());
        if verify {
            run(&db.seat, &worker, &owner, false);
        }
        let (step, asked) = ask(&worker, &owner);
        let held = hold(&db.seat, &step);
        let empty = if verify {
            json!({"keep":[]})
        } else {
            json!({"facts":[]})
        };
        let proposal = read_one(&worker, &step, &asked, &Json(empty.to_string()));
        assert_eq!(proposal.kind, "memory");
        assert!(proposal.made_from.is_empty());
        assert_eq!(parse(&proposal.body.0), json!({"facts":[]}));
        write(&db.seat, held, proposal);
        assert_eq!(ask(&worker, &owner).0.basis, guarded(second));
        silent(&Recall::new(db.seat.clone()), &owner, &context());
    }
}

#[test]
fn malformed_messages_give_up_without_a_model_then_advance() {
    let db = Scratch::new();
    let (worker, owner, _) = verified(db.seat.clone());
    let bad = second_source();
    close(&db.seat, &owner, &bad, &[("", STANDING)]);
    let next = SourceRef {
        id: "third".into(),
        revision: 1,
    };
    close(&db.seat, &owner, &next, &conversation());
    let Some(Todo::Ready(step, proposal)) = block(worker.next(&owner, At(1))).unwrap() else {
        panic!("expected a ready refusal");
    };
    assert_eq!(step.basis, [bad]);
    let [proposal]: [Proposal; 1] = proposal.try_into().unwrap();
    assert_eq!(proposal.kind, "give_up");
    assert_eq!(proposal.made_from, step.basis);
    write(&db.seat, hold(&db.seat, &step), proposal);
    assert_eq!(ask(&worker, &owner).0.basis, guarded(next));
}

fn guarded(source: SourceRef) -> [SourceRef; 3] {
    let [a, b] = citations(source.revision);
    [source, a, b]
}

#[test]
fn empty_stretch_settles_without_a_model() {
    let db = Scratch::new();
    let (worker, owner, _) = verified(db.seat.clone());
    let empty = second_source();
    close(&db.seat, &owner, &empty, &[]);
    let Some(Todo::Ready(step, proposal)) = block(worker.next(&owner, END)).unwrap() else {
        panic!("expected a ready empty memory");
    };
    assert_eq!(step.basis, [empty]);
    let [proposal]: [Proposal; 1] = proposal.try_into().unwrap();
    assert_eq!(proposal.kind, "memory");
    assert_eq!(parse(&proposal.body.0), json!({"facts":[]}));
    assert!(proposal.made_from.is_empty());
    write(&db.seat, hold(&db.seat, &step), proposal);
    assert!(block(worker.next(&owner, END)).unwrap().is_none());
}

fn same_prefix(first: &Private, second: &Private) {
    assert_eq!(first.lane, second.lane);
    assert_eq!(first.instructions, second.instructions);
    assert_eq!(first.shape, second.shape);
    assert_ne!(first.input, second.input);
}

#[test]
fn different_sources_share_a_prefix_for_each_stage() {
    let db = Scratch::new();
    let (worker, owner, _) = fixture(db.seat.clone());
    let rainy = format!("{TOPIC} It was rainy.");
    close(&db.seat, &owner, &second_source(), &[("c", &rainy)]);
    let (first, draw) = ask(&worker, &owner);
    run(&db.seat, &worker, &owner, false);
    let (_, verify) = ask(&worker, &owner);
    assert_ne!(draw.lane, verify.lane);
    run(&db.seat, &worker, &owner, true);
    let (second, draw_again) = ask(&worker, &owner);
    assert_ne!(first.basis, second.basis);
    same_prefix(&draw, &draw_again);
    let wrong = Asked {
        run: &draw,
        answer: &answer(false),
    };
    assert!(worker.read(&second, &[wrong]).is_err());
    let mut reply = json!({"facts":[facts()["facts"][1]]});
    reply["facts"][0]["message"] = json!("c");
    let proposal = read_one(&worker, &second, &draw_again, &Json(reply.to_string()));
    assert_eq!(proposal.kind, "draft");
    assert_eq!(proposal.made_from, [line_ref("c", 1)]);
    reply["facts"][0]["start"] = json!(0);
    reply["facts"][0]["end"] = json!(TOPIC.len());
    assert_eq!(parse(&proposal.body.0), reply);
    write(&db.seat, hold(&db.seat, &second), proposal);
    same_prefix(&verify, &ask(&worker, &owner).1);
}

#[test]
fn shortened_requests_only_support_whole_retained_messages() {
    let db = Scratch::new();
    let (worker, owner, _) = fixture(db.seat.clone());
    for verify in [false, true] {
        if verify {
            let (step, asked) = ask(&worker, &owner);
            let draft = read_one(
                &worker,
                &step,
                &asked,
                &Json(json!({"facts":[facts()["facts"][1]]}).to_string()),
            );
            write(&db.seat, hold(&db.seat, &step), draft);
        }
        let (step, asked) = ask(&worker, &owner);
        let short = worker.shorter(&step, &asked).unwrap();
        same_prefix(&asked, &short);
        let lines = conversation().map(|(id, text)| {
            json!({"by":"person","id":id,"revision":1,"at":SPOKEN.0,"date":DATE,"text":text})
        });
        assert_eq!(parse(&asked.input)["lines"], json!(lines));
        assert_eq!(parse(&short.input)["lines"], json!([lines[1]]));
        assert!(worker.shorter(&step, &short).is_none());
        let reply = if verify {
            Json(json!({"keep":[0]}).to_string())
        } else {
            answer(false)
        };
        let proposal = read_one(&worker, &step, &short, &reply);
        assert_eq!(proposal.made_from, [line_ref("b", 1)]);
        let mut expected = json!({"facts":[stored()["facts"][1]]});
        if !verify {
            expected["unread"] = json!(["a"]);
        }
        assert_eq!(parse(&proposal.body.0), expected);
    }
}

#[test]
fn verification_cannot_shorten_away_either_cited_line() {
    let db = Scratch::new();
    let (worker, owner, _) = fixture(db.seat.clone());
    run(&db.seat, &worker, &owner, false);
    let (step, asked) = ask(&worker, &owner);
    assert!(worker.shorter(&step, &asked).is_none());
    let proposal = read_one(&worker, &step, &asked, &answer(true));
    assert_eq!(parse(&proposal.body.0), stored());
}

#[test]
fn public_commit_seat_rules() {
    let broken = seat_test::broken(Scratch::new);
    assert!(broken.is_empty(), "broken seat rules: {broken:?}");
}

#[test]
fn late_or_private_end_does_not_wake_a_worker() {
    use psys_outlets::outlets::{Ended, EndedIn, Look};
    let db = Scratch::new();
    let (worker, owner, _) = fixture(db.seat.clone());
    let recall = Recall::new(db.seat.clone());
    let mut input = EndedIn {
        owner: owner.clone(),
        session: None,
        label: "draw".into(),
    };
    let mut cx = context();
    let wake = |input: &EndedIn, cx: &Cx| block(Plug::<Ended>::at(&recall, input, cx)).unwrap();
    assert_eq!(wake(&input, &cx), Look::Nothing);
    input.session = Some("closed".into());
    assert_eq!(wake(&input, &cx), Look::Soon);
    cx.now = cx.deadline;
    assert_eq!(wake(&input, &cx), Look::Nothing);
    let (_, run) = ask(&worker.at_night(), &owner);
    assert_eq!(run.urgency, psys_outlets::run::Urgency::Idle);
    assert!(
        block(db.seat.done("moirai", &owner, 0, 10))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn recalled_note_falls_when_only_the_memory_record_is_withdrawn() {
    let db = Scratch::new();
    let (_, owner, source) = verified(db.seat.clone());
    let seq = memory_seq(&db.seat, &owner);
    let record = line_ref(&format!("record:{seq}"), 1);
    let notes = heard(&Recall::new(db.seat.clone()), &owner, &context());
    let refs = &notes[0].from;
    assert!(block(db.seat.fallen(refs)).unwrap().is_empty());

    db.withdraw(&record.id);
    assert!(
        block(db.seat.fallen(&citations(source.revision)))
            .unwrap()
            .is_empty()
    );
    silent(&Recall::new(db.seat.clone()), &owner, &context());
    assert_eq!(block(db.seat.fallen(refs)).unwrap(), [record]);
}

#[test]
fn replayed_notes_identify_withdrawn_sources_after_a_restart() {
    let mut db = Scratch::new();
    let (_, owner, source) = verified(db.seat.clone());
    let notes = opening(&Recall::new(db.seat.clone()), &owner, &context());
    let refs = &notes[0].from;
    assert!(block(db.seat.fallen(refs)).unwrap().is_empty());
    check_note(
        &notes,
        &citations(source.revision),
        memory_seq(&db.seat, &owner),
        &[0],
    );
    withdraw_conversation(&db, &source);
    db.reopen();
    let (worker, _, _) = fixture(db.seat.clone());
    assert_eq!(&block(db.seat.fallen(refs)).unwrap(), refs);
    assert!(block(worker.next(&owner, At(9))).unwrap().is_none());
    silent(&Recall::new(db.seat.clone()), &owner, &context());
}

/// Compiles only while recall needs nothing beyond reading. This type cannot
/// claim, commit or stop anything.
#[test]
fn recall_runs_on_a_handle_that_cannot_write() {
    struct ReadOnly;
    impl RecordReader for ReadOnly {
        fn read<'a>(
            &'a self,
            _: &'a str,
            _: &'a Owner,
            _: u64,
            _: usize,
        ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn done<'a>(
            &'a self,
            _: &'a str,
            _: &'a Owner,
            _: u64,
            _: usize,
        ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn fallen<'a>(
            &'a self,
            _: &'a [SourceRef],
        ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn fallen_since<'a>(
            &'a self,
            _: u64,
            _: usize,
        ) -> BoxFuture<'a, Result<Vec<(u64, SourceRef)>, Unsure>> {
            Box::pin(async { Ok(vec![]) })
        }
    }
    let owner = Owner::new("product", "person", "agent").unwrap();
    silent(&Recall::new(Arc::new(ReadOnly)), &owner, &context());
}

#[test]
fn a_date_is_the_persons_own_day() {
    // 2026-12-31 20:30 UTC is already the new year in Seoul.
    let at = super::At(1_798_749_000_000);
    for (offset, date) in [
        (None, "2026-12-31"),
        (Some(0), "2026-12-31"),
        (Some(540), "2027-01-01"),
        (Some(-300), "2026-12-31"),
    ] {
        assert_eq!(super::day(at, offset), date, "{offset:?}");
    }
    assert_eq!(super::day(super::At(0), Some(-300)), "1970-01-01");
}
