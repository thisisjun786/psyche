// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_cognition::mind::recall::MemoryView;
use psys_outlets::{
    commit::{Claimed, Committed},
    outlets::{Cx, Heard, HeardIn, Outlet, Plug},
    past::LineGroup,
};
use psys_types::{Cancel, Json};
use serde_json::{Value, json};

mod year;

fn owner() -> Owner {
    Owner::new("desk", "sam", "ada").unwrap()
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

/// Conversations that ended, at times the test chooses.
#[derive(Default)]
struct Diary(Mutex<Vec<(Stretch, At)>>);

impl Diary {
    fn add(&self, id: &str, at: At, lines: Vec<What>) {
        let lines = lines
            .into_iter()
            .enumerate()
            .map(|(n, what)| Line {
                source: source(&format!("line/{id}/{n}")),
                of: None,
                at,
                utc_offset_min: None,
                what,
            })
            .collect();
        let run = Stretch {
            source: source(&format!("run/{id}")),
            // `talk/2` is the second exchange of `talk`.
            session: id.split('/').next().unwrap().into(),
            lines,
        };
        self.0.lock().unwrap().push((run, at));
    }

    fn ended_runs(&self) -> Vec<Ended> {
        let flat = |(stretch, at): &(Stretch, At)| {
            let (stretch, groups) = (stretch.clone(), vec![]);
            (GroupedStretch { stretch, groups }, *at)
        };
        carry(self.0.lock().unwrap().iter().map(flat).collect(), |_| {
            Some(None)
        })
    }

    /// A child started by this run settles now.
    fn settle(&self, id: &str, at: At, task: &str) {
        let mut all = self.0.lock().unwrap();
        let run = all.iter_mut().find(|(run, _)| run.source.id == id);
        let run = &mut run.unwrap().0;
        run.source.revision += 1;
        let source = source(&format!("line/{id}/{}", run.source.revision));
        run.lines.push(Line {
            source,
            of: None,
            at,
            utc_offset_min: None,
            what: What::Did {
                tool: "delegate".into(),
                args: Json(json!({"name":"a","task":task}).to_string()),
                how: How::Done,
                text: "ok".into(),
            },
        });
    }

    /// Forget one message, as the journal reports it afterwards.
    fn withdraw(&self, line: &str) {
        for (run, _) in self.0.lock().unwrap().iter_mut() {
            let before = run.lines.len();
            run.lines.retain(|l| l.source.id != line);
            run.source.revision += u64::from(run.lines.len() < before);
        }
    }
}

impl Past for Diary {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        let all = self.0.lock().unwrap();
        let ended = all.iter().map(|(run, at)| (run.source.clone(), *at));
        let ended = ended.collect();
        Box::pin(async { Ok(ended) })
    }

    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        let all = self.0.lock().unwrap();
        let found = all.iter().find(|(run, _)| run.source == *source);
        let found = found.map(|(run, _)| run.clone());
        Box::pin(async { Ok(found) })
    }
}

/// Let the worker finish everything it has at this time, with statements
/// extracted by a script. Returns the questions that a model got, by label.
async fn work(worker: &Tended, seat: &dyn CoreSeat, now: At) -> Vec<(String, Value)> {
    let mut questions = vec![];
    while let Some(todo) = worker.next(&owner(), now).await.unwrap() {
        let (step, rows) = match todo {
            Todo::Ready(step, rows) => (step, rows),
            Todo::Ask(step, runs) => {
                let run = &*runs.first;
                let input: Value = serde_json::from_str(&run.input).unwrap();
                let answer = match &*run.label {
                    "form_draw" => {
                        let lines = input["new"].as_array().unwrap();
                        let claims: Vec<_> = lines.iter().filter_map(statement).collect();
                        json!({ "claims": claims })
                    }
                    "moirai_reading" => impression(&input),
                    label => panic!("{label}: {input}"),
                };
                questions.push((run.label.clone(), input));
                let answer = Json(answer.to_string());
                let asked = [Asked {
                    run,
                    answer: &answer,
                }];
                let rows = worker.read(&step, &asked).unwrap();
                (step, rows)
            }
        };
        let Claimed::Yours(claim) = seat.claim(step, now, 30_000, 3).await.unwrap() else {
            panic!("the step is not free")
        };
        let done = claim
            .commit_with(seat, |seat, claim| seat.commit(claim, rows))
            .await
            .unwrap();
        assert!(matches!(done, Committed::Written(_)), "{done:?}");
    }
    questions
}

/// A guess about the person, if an observation names them.
fn impression(input: &Value) -> Value {
    let rows = input["claims"].as_array().unwrap();
    let fresh = |row: &&Value| row["fresh"] == true && row["about"][0] == "Mira";
    let found = rows.iter().find(fresh).map(|row| {
        json!({"about":["Mira"],"guess":"Mira may want a quieter life.",
            "because":"The move.","sources":[row["id"]],"replaces":null})
    });
    json!({"readings": found.into_iter().collect::<Vec<_>>()})
}

/// Statements of the person. Questions and answers state nothing new.
fn statement(line: &Value) -> Option<Value> {
    let text = line["text"].as_str().unwrap();
    if !["sam", "Mira"].contains(&line["speaker"].as_str().unwrap()) || text.ends_with('?') {
        return None;
    }
    let (kind, about) = if text.starts_with("Orchard") {
        ("event", json!(["Orchard"]))
    } else if text.starts_with("Mira is also known as") {
        ("fact", json!(["Mira", "Mimi"]))
    } else if text.starts_with("Mira") {
        ("event", json!(["Mira"]))
    } else if let Some((grove, _)) = text.split_once(" grove ") {
        ("fact", json!([grove]))
    } else {
        ("fact", json!([]))
    };
    Some(
        json!({"line":line["line"],"text":text,"holder":line["speaker"],
        "kind":kind,"about":about}),
    )
}

fn cx(now: At, limit: u64) -> Cx {
    Cx {
        now,
        deadline: At(now.0 + limit),
        cancel: Cancel::default(),
        utc_offset_min: None,
    }
}

fn person(text: &str) -> What {
    What::Said {
        by: By::Person,
        text: text.into(),
    }
}

fn agent(text: &str) -> What {
    What::Said {
        by: By::Agent,
        text: text.into(),
    }
}

fn noted(ids: &[u64]) -> What {
    What::Noted {
        plug: "moirai.heard".into(),
        text: String::new(),
        from: ids.iter().map(|id| (&record(*id)).into()).collect(),
    }
}

/// Signals per memory after one run, given these memories.
fn signals(memories: &[&str], lines: Vec<What>) -> Vec<(u64, Signal)> {
    let diary = Diary::default();
    diary.add("one", At(5), lines);
    let texts = (1..).map(record).zip(memories.iter().map(|m| (*m).into()));
    reports(&diary.ended_runs()[0], &texts.collect())
        .into_iter()
        .map(|r| (sequence(&r.source).unwrap(), r.signal))
        .filter(|(_, signal)| *signal != Signal::Exposed)
        .collect()
}

#[test]
fn only_an_answer_that_repeats_a_memory_confirms_its_use() {
    use Signal::{ConfirmedUse, HandoffAttached};
    let boat = ["The boat is moored at berth 14 in Lisbon."];
    let ask = person("Where is the boat?");
    let run = |answer| vec![ask.clone(), noted(&[1]), agent(answer)];
    assert_eq!(
        signals(&boat, run("Berth 14, Lisbon.")),
        [(1, ConfirmedUse)]
    );
    // Shown and ignored, or only the question's own words came back.
    assert_eq!(signals(&boat, run("I am not sure.")), []);
    assert_eq!(signals(&boat, run("Which boat do you mean?")), []);
    // The person said it. The memory added nothing.
    let told = vec![
        person("My boat is moored at berth 14 in Lisbon."),
        noted(&[1]),
        agent("Berth 14 in Lisbon, noted."),
    ];
    assert_eq!(signals(&boat, told), []);
    // It was never given to this run.
    let unseen = vec![ask.clone(), agent("Berth 14, Lisbon.")];
    assert_eq!(signals(&boat, unseen), []);

    let budget = [
        "The budget is 400 euros.",
        "The budget is 500 euros.",
        "The budget is 500 euros now.",
    ];
    let run = vec![
        person("What is the budget?"),
        noted(&[1, 2, 3]),
        agent("It is 500 euros."),
    ];
    // Neither an old value nor chance overlap. Copies share the use.
    assert_eq!(
        signals(&budget, run),
        [(2, ConfirmedUse), (3, ConfirmedUse)]
    );
    let korean = ["보트는 리스본 14번 선착장에 있다."];
    let run = vec![
        person("보트 어디 있어?"),
        noted(&[1]),
        agent("리스본의 14번 선착장이에요."),
    ];
    assert_eq!(signals(&korean, run), [(1, ConfirmedUse)]);

    let handoff = |how| {
        vec![
            person("Have someone check on it."),
            noted(&[1]),
            What::Did {
                tool: "delegate".into(),
                args: Json(r#"{"name":"a","task":"Go to berth 14 in Lisbon"}"#.into()),
                how,
                text: "ok".into(),
            },
            agent("Done."),
        ]
    };
    assert_eq!(signals(&boat, handoff(How::Done)), [(1, HandoffAttached)]);
    // A refused or uncertain start carried nothing.
    assert_eq!(signals(&boat, handoff(How::Blocked)), []);
    assert_eq!(signals(&boat, handoff(How::Unknown)), []);
}

#[test]
fn a_memory_given_earlier_in_the_session_counts_until_it_is_cut() {
    let texts = BTreeMap::from([(record(1), "The boat is at berth 14 in Lisbon.".to_owned())]);
    let diary = Diary::default();
    let follow_up = || vec![person("Write that down."), agent("Berth 14, Lisbon.")];
    diary.add("talk/1", At(1), vec![noted(&[1]), agent("Hello.")]);
    diary.add("talk/2", At(2), follow_up());
    diary.add("other/1", At(3), follow_up());
    diary.add("talk/3", At(4), vec![person("It is berth 14 in Lisbon.")]);
    diary.add("talk/4", At(5), follow_up());
    let events = |runs: Vec<Ended>| -> Vec<_> {
        let all = runs.iter().flat_map(|run| reports(run, &texts));
        all.map(|report| report.event).collect()
    };
    // It is shown once. After the person said it, the answer proves nothing.
    let expected = ["run/talk/1#shown", "run/talk/2#used"];
    assert_eq!(events(diary.ended_runs()), expected);

    // Two exchanges at 10 and 20, and a cut that keeps or drops the first.
    let cut = |after_cut| {
        let runs = diary.0.lock().unwrap();
        let grouped = |n: usize, exchange, after_cut| {
            let (stretch, at) = runs[n].clone();
            let group = LineGroup {
                after_cut,
                exchange,
            };
            let groups = vec![group; stretch.lines.len()];
            (GroupedStretch { stretch, groups }, at)
        };
        events(carry(
            vec![grouped(0, 10, 0), grouped(1, 20, after_cut)],
            |_| Some(None),
        ))
    };
    assert_eq!(cut(9), expected);
    assert_eq!(cut(10), ["run/talk/1#shown"]);
}

#[test]
fn an_event_keeps_its_id_when_the_run_is_read_again() {
    let texts = BTreeMap::from([(record(1), "The code is 4417.".to_owned())]);
    let diary = Diary::default();
    diary.add("a", At(5), vec![noted(&[1]), agent("4417")]);
    let read = || {
        let reports = reports(&diary.ended_runs()[0], &texts);
        reports.into_iter().map(|r| r.event).collect::<Vec<_>>()
    };
    let first = read();
    assert_eq!(first, ["run/a#shown", "run/a#used"]);
    // Something else in the run was withdrawn, so its revision rose.
    diary.0.lock().unwrap()[0].0.source.revision += 1;
    assert_eq!(read(), first);
}

#[test]
fn a_handoff_is_dated_by_the_child_that_carried_the_memory() {
    let texts = [
        (1, "The boat is at berth 14 in Lisbon."),
        (2, "Tea is stored in the attic."),
    ];
    let texts = texts.map(|(id, text)| (record(id), text.to_owned())).into();
    let diary = Diary::default();
    diary.add("a", At(5), vec![noted(&[1, 2]), agent("Done.")]);
    let handoffs = |since: Option<At>| -> Vec<_> {
        let mut runs = diary.ended_runs();
        runs[0].since = since;
        let all = reports(&runs[0], &texts).into_iter();
        let all = all.filter(|r| r.signal == Signal::HandoffAttached);
        all.map(|r| (sequence(&r.source).unwrap(), r.at.0))
            .collect()
    };
    diary.settle("run/a", At(60), "Fetch tea from the attic");
    diary.settle("run/a", At(10), "Go to berth 14 in Lisbon");
    let expected = [(1, 10), (2, 60)];
    assert_eq!(handoffs(None), expected);
    // The next child with the same memory is no new handoff of this run.
    diary.settle("run/a", At(70), "Clean berth 14 in Lisbon");
    assert_eq!(handoffs(None), expected);
    assert_eq!(handoffs(Some(At(30))), [(2, 60)]);
    assert_eq!(handoffs(Some(At(60))), []);
}

#[test]
fn late_handoffs_of_a_long_backlog_hide_no_use() {
    const RUNS: u64 = 300;
    let texts = BTreeMap::from([(record(1), "The boat is at berth 14 in Lisbon.".to_owned())]);
    let diary = Diary::default();
    for n in 1..=RUNS {
        let lines = vec![noted(&[1]), agent("Berth 14, Lisbon.")];
        diary.add(&n.to_string(), At(n), lines);
        // Every child settles after the last run.
        diary.settle(
            &format!("run/{n}"),
            At(RUNS + n),
            "Go to berth 14 in Lisbon",
        );
    }
    let mut row = psys_cognition::mind::hygiene::Stored::new(Memory {
        source: record(1),
        text: String::new(),
        created_at: Moment(0),
        prune_at: Moment(1),
        private: true,
        retention: Retention::Standard,
        opening: Opening::None,
    });
    let runs = diary.ended_runs();
    // The second report comes from another session.
    for _ in 0..2 {
        for batch in batches(runs.iter().map(|run| reports(run, &texts))) {
            let from: BTreeSet<_> = batch.iter().map(|r| r.event.split('#').next()).collect();
            assert!(from.len() <= RECENT_RUNS);
            for r in batch {
                let _ = row.apply(&r.event, r.signal, r.at);
            }
        }
    }
    let usage = row.usage;
    let counts = [usage.exposures, usage.confirmed, usage.handoffs];
    assert_eq!(counts, [RUNS; 3]);
}

#[test]
fn only_a_claim_stored_as_a_standing_request_is_kept_for_good() {
    assert!(standing(r#"{"text":"Use metric units.","always":true}"#));
    assert!(!standing(r#"{"text":"Use metric units.","always":false}"#));
    assert!(!standing(r#"{"text":"They always run."}"#));
}

async fn claims(seat: &dyn CoreSeat) -> Vec<Claim> {
    let rows = seat.read(engine::NAME, &owner(), 0, 100).await.unwrap();
    rows.into_iter()
        .filter(|row| row.proposal.kind == engine::kind::CLAIM)
        .map(|row| serde_json::from_str(&row.proposal.body.0).unwrap())
        .collect()
}

#[derive(Default)]
struct Seen(Mutex<Vec<(u64, RankAudit)>>, Arc<Habits>);

impl UsageLedger for Seen {
    fn habits(&self, _: &Owner) -> Arc<Habits> {
        self.1.clone()
    }

    fn ranked(&self, _: &Owner, _: Moment, ranks: Vec<(u64, RankAudit)>) {
        self.0.lock().unwrap().extend(ranks);
    }
}

#[tokio::test]
async fn an_offer_that_was_not_stored_does_not_use_up_the_requests_of_a_rest() {
    let dir = tempfile::tempdir().unwrap();
    let seat: Arc<dyn CoreSeat> = Arc::new(crate::seat::open(dir.path().join("seat")).unwrap());
    seat.start(engine::NAME).await.unwrap();
    let diary = Arc::new(Diary::default());
    let engine = crate::live::memory_engine(
        seat.clone(),
        diary.clone(),
        Arc::new(MemoryView::default()),
        "scripted".into(),
    );
    let worker = Tended::new(engine, diary.clone(), None);
    let groves = ["Birch", "Cedar", "Maple", "Willow", "Aspen", "Alder"];
    let said = |state: &str| {
        let line = |name: &&str| person(&format!("{name} grove {state}."));
        groves.iter().map(line).collect()
    };
    diary.add("talk/1", At(5_000), said("needs shade"));
    diary.add("talk/2", At(9_000), said("faces north"));
    work(&worker, seat.as_ref(), At(5_000)).await;
    work(&worker, seat.as_ref(), At(9_000)).await;

    let now = At(9_000 + REST_MS);
    let mut stored = BTreeMap::new();
    while let Some(todo) = worker.next(&owner(), now).await.unwrap() {
        let (step, rows) = match todo {
            // What needs no model does not count.
            Todo::Ready(step, rows) => (step, rows),
            Todo::Ask(offered, _) => {
                // The first offer is lost, so the same step comes back.
                let again = worker.next(&owner(), now).await.unwrap();
                let Some(Todo::Ask(step, runs)) = again else {
                    panic!("the step is still due")
                };
                assert_eq!(step.key, offered.key);
                *stored.entry(runs.first.label.clone()).or_insert(0) += 1;
                let answer = match &*runs.first.label {
                    "moirai_reading" => json!({"readings":[]}),
                    _ => json!({"groups":[]}),
                };
                let answer = Json(answer.to_string());
                let asked = [Asked {
                    run: &runs.first,
                    answer: &answer,
                }];
                let rows = worker.read(&step, &asked).unwrap();
                (step, rows)
            }
        };
        let Claimed::Yours(claim) = seat.claim(step, now, 30_000, 3).await.unwrap() else {
            panic!("the step is not free")
        };
        claim
            .commit_with(seat.as_ref(), |seat, claim| seat.commit(claim, rows))
            .await
            .unwrap();
    }
    // Twelve statements are one reading. Two groves wait for the next rest.
    let expected = [("moirai_page", ASKS_PER_REST), ("moirai_reading", 1)];
    assert_eq!(
        stored,
        expected.map(|(label, n)| (label.to_owned(), n)).into()
    );
}

#[tokio::test]
async fn pages_wait_until_the_conversation_rests_and_then_stop() {
    use psys_cognition::mind::{claim::Kind, recall::Selection};
    let dir = tempfile::tempdir().unwrap();
    let seat: Arc<dyn CoreSeat> = Arc::new(crate::seat::open(dir.path().join("seat")).unwrap());
    seat.start(engine::NAME).await.unwrap();
    let diary = Arc::new(Diary::default());
    let ledger = Arc::new(Seen::default());
    let engine = crate::live::memory_engine(
        seat.clone(),
        diary.clone(),
        Arc::new(MemoryView::default()),
        "scripted".into(),
    )
    .with_usage(ledger.clone());
    let worker = Tended::new(engine.clone(), diary.clone(), None);
    let pages = async || {
        let all = claims(seat.as_ref()).await;
        all.iter().filter(|c| c.kind == Kind::Page).count()
    };
    let wake = async |now| worker.wake_at(&owner(), At(now)).await.unwrap();
    // Nobody has said anything yet.
    assert_eq!(wake(1_000).await, None);

    let said = |n| vec![person(&format!("Orchard parcel {n} was planted."))];
    diary.add("a", At(5_000), said(1));
    diary.add("b", At(9_000), said(2));
    work(&worker, seat.as_ref(), At(9_000)).await;
    assert_eq!((claims(seat.as_ref()).await.len(), pages().await), (2, 0));
    let rested = 9_000 + REST_MS;
    assert_eq!(wake(9_000).await, Some(At(rested)));
    work(&worker, seat.as_ref(), At(rested - 1)).await;
    assert_eq!(pages().await, 0);
    work(&worker, seat.as_ref(), At(rested)).await;
    assert_eq!(pages().await, 1);
    // An idle session has no more reason to wake.
    assert_eq!(wake(rested).await, None);
    diary.add("c", At(rested + 1), said(3));
    work(&worker, seat.as_ref(), At(rested + 1)).await;
    assert_eq!(wake(rested + 1).await, Some(At(rested + 1 + REST_MS)));

    // Recall reports why it chose what it delivered, and nothing else.
    let ask = async |words: &str| {
        let input = HeardIn {
            owner: owner(),
            session: words.into(),
            words: words.into(),
        };
        let now = cx(At(rested + 2), Heard::LIMIT_MS);
        Plug::<Heard>::at(&engine, &input, &now).await.unwrap()
    };
    assert!(ask("Zeppelin?").await.is_empty());
    assert!(ledger.0.lock().unwrap().is_empty());
    assert!(!ask("When was Orchard parcel 2 planted?").await.is_empty());
    let ranks = ledger.0.lock().unwrap();
    assert!(
        ranks
            .iter()
            .any(|(_, r)| r.selection == Selection::Selected)
    );
}

#[tokio::test]
async fn a_short_process_leaves_names_readings_and_pages_to_the_next_one() {
    use psys_cognition::mind::claim::Kind;
    use psys_outlets::outlets::{Opening as OpeningNote, OpeningIn};
    let dir = tempfile::tempdir().unwrap();
    let seat: Arc<dyn CoreSeat> = Arc::new(crate::seat::open(dir.path().join("seat")).unwrap());
    seat.start(engine::NAME).await.unwrap();
    let diary = Arc::new(Diary::default());
    // Each process has an index and a worker of its own.
    let process = || {
        let engine = crate::live::memory_engine(
            seat.clone(),
            diary.clone(),
            Arc::new(MemoryView::default()),
            "scripted".into(),
        )
        .with_person_label(owner(), "Mira".into());
        (Tended::new(engine.clone(), diary.clone(), None), engine)
    };
    let kinds = async || {
        let all = claims(seat.as_ref()).await;
        let built = all.into_iter().filter(|c| !c.derived_from.is_empty());
        built.map(|c| (c.kind, c.text)).collect::<Vec<_>>()
    };
    let labels = |asked: &[(String, Value)]| -> Vec<_> {
        asked.iter().map(|(label, _)| label.clone()).collect()
    };
    let said = ["Mira is also known as Mimi.", "Mira sold the flat in town."];
    diary.add("a", At(4_000), said.map(person).into());
    diary.add("b", At(5_000), vec![person("Mira moved to the coast.")]);
    let asked = work(&process().0, seat.as_ref(), At(5_001)).await;
    assert!(labels(&asked).iter().all(|label| label == "form_draw"));
    assert_eq!(asked[0].1["new"][0]["speaker"], "Mira");
    let stored = claims(seat.as_ref()).await;
    assert!(stored.len() == 3 && stored.iter().all(|c| c.holder == "Mira"));
    let early = process().0;
    assert!(
        work(&early, seat.as_ref(), At(5_000 + REST_MS - 1))
            .await
            .is_empty()
    );
    assert!(kinds().await.is_empty());

    // It opens after the rest, and does not wait another ten minutes.
    let (worker, mind) = process();
    let now = At(5_000 + REST_MS);
    let asked = work(&worker, seat.as_ref(), now).await;
    // The stated alias and the page took no model.
    assert_eq!(labels(&asked), ["moirai_reading"]);
    let built = kinds().await;
    assert_eq!(built[0].1, "Mira is another name for Mimi.");
    assert!(built[1].1.contains("Mira may want a quieter life."));
    let pages = |built: &[(Kind, String)]| {
        let pages = built.iter().filter(|(kind, _)| *kind == Kind::Page);
        pages.map(|(_, text)| text.clone()).collect::<Vec<_>>()
    };
    let first = pages(&built);
    assert!(built[2].0 == Kind::Page && first.len() == 1, "{built:?}");
    assert!(first[0].contains("sold the flat"), "{first:?}");
    let input = OpeningIn {
        owner: owner(),
        session: "next".into(),
    };
    let at = cx(now, OpeningNote::LIMIT_MS);
    let notes = Plug::<OpeningNote>::at(&mind, &input, &at).await.unwrap();
    assert!(notes[0].text.contains("quieter life"), "{notes:?}");
    // Nothing is left, here or in another process.
    assert!(work(&process().0, seat.as_ref(), now).await.is_empty());
    assert_eq!(kinds().await, built);

    // A later fact revises the page after the next rest.
    let later = At(now.0 + 1);
    diary.add("c", later, vec![person("Mira bought a small boat.")]);
    work(&process().0, seat.as_ref(), later).await;
    assert_eq!(pages(&kinds().await), first);
    work(&process().0, seat.as_ref(), At(later.0 + REST_MS)).await;
    let revised = pages(&kinds().await);
    assert!(
        revised.len() == 2 && revised[1].contains("small boat"),
        "{revised:?}"
    );
}

#[tokio::test]
async fn mail_that_arrives_does_not_disturb_the_rest_of_the_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let seat: Arc<dyn CoreSeat> = Arc::new(crate::seat::open(dir.path().join("seat")).unwrap());
    seat.start(engine::NAME).await.unwrap();
    let (talks, all) = (Arc::new(Diary::default()), Arc::new(Diary::default()));
    let view = Arc::new(MemoryView::default());
    let engine = crate::live::memory_engine(seat.clone(), all.clone(), view, "scripted".into());
    let worker = Tended::new(engine, all.clone(), None).with_talks(talks.clone());
    for diary in [&talks, &all] {
        diary.add("a", At(5_000), vec![person("Mira sold the flat in town.")]);
    }
    let now = At(5_000 + REST_MS);
    all.add("mail", now, vec![person("Mira moved to the coast.")]);
    work(&worker, seat.as_ref(), now).await;
    let stored = async || claims(seat.as_ref()).await.len();
    // Two statements, an impression and a page.
    assert_eq!(stored().await, 4);
    // What arrives later in the same rest is still built on.
    let later = At(now.0 + 1);
    all.add("mail/2", later, vec![person("Mira bought a small boat.")]);
    work(&worker, seat.as_ref(), later).await;
    assert!(stored().await > 5);
}
