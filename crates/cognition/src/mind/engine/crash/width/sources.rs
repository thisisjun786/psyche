// SPDX-License-Identifier: AGPL-3.0-only
//! Source filters and rules that the person withdrew, through the public
//! worker and plugs.
use super::*;
use crate::mind::{
    claim::{Layer, Quote, Ref},
    engine::ExtractSourceFilter::{self, All, PersonAndActions, PersonOnly},
    recall::Limits,
    workspace::{Workspace, WorkspaceScope, Workspaces},
};
use psys_outlets::{
    Cancel,
    outlets::{Cx, Heard, HeardIn, How, Note, Opening, OpeningIn, Plug, Shortening, ShorteningIn},
};

const TASTE: &str = "I love quiet cafes.";
const RULE: &str = "From now on, answer in one paragraph.";
const PROJECT: &str = "The Aurora build uses port 8123.";
const ACT: &str = "Aurora restarted on port 8123.";

fn reply() -> String {
    format!(
        "Understood. {}Shall I restart Aurora now?",
        "Quiet places are pleasant. ".repeat(40)
    )
}

/// The identity of a line starts with the folder it was said in.
struct Folders;

impl Workspaces for Folders {
    fn of<'a>(
        &'a self,
        _: &'a Owner,
        lines: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Option<Workspace>>, Unsure>> {
        let of = |line: &String| Workspace::from_id(line.split_once('/')?.0);
        Box::pin(async move { Ok(lines.iter().map(of).collect()) })
    }
}

fn talk(lines: Vec<What>) -> Stretch {
    let source = |id: String| SourceRef { id, revision: 1 };
    Stretch {
        source: source("talk".into()),
        session: "session".into(),
        lines: lines
            .into_iter()
            .enumerate()
            .map(|(i, what)| Line {
                source: source(format!("alpha/{i}")),
                what,
                at: At(1 + i as u64),
                of: None,
                utc_offset_min: None,
            })
            .collect(),
    }
}

fn conversation() -> Stretch {
    let said = |by, text: &str| What::Said {
        by,
        text: text.into(),
    };
    talk(vec![
        said(By::Person, TASTE),
        said(By::Person, RULE),
        said(By::Person, PROJECT),
        said(By::Agent, &reply()),
        said(By::Person, "Yes, do that."),
        What::Did {
            tool: "restart".into(),
            args: Json("{}".into()),
            how: How::Done,
            text: ACT.into(),
        },
    ])
}

fn worker(seat: &Arc<Seat>, talk: &Stretch, filter: ExtractSourceFilter, here: &str) -> Engine {
    Engine::new(
        seat.clone(),
        Arc::new(Talks(vec![talk.clone()])),
        Arc::new(MemoryView::default()),
        "offline".into(),
    )
    .with_extract_sources(filter)
    .with_workspace(WorkspaceScope::new(
        Workspace::from_id(here).unwrap(),
        Arc::new(Folders),
    ))
}

fn started() -> (Scratch, Arc<Seat>) {
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    (dir, seat)
}

/// Answer each request with every short line it shows, as a model would.
fn settle(seat: &Seat, engine: &Engine) -> Vec<Private> {
    let mut asked = Vec::new();
    while let Some(todo) = block(engine.next(&owner(), NOW)).unwrap() {
        assert!(asked.len() < 16, "worker did not settle");
        match todo {
            Todo::Ready(step, rows) => write(seat, lease(seat, step, NOW), rows),
            Todo::Ask(step, runs) => {
                let run = *runs.first;
                let input: Value = serde_json::from_str(&run.input).unwrap();
                let claims: Vec<_> = input["new"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|row| row["text"].as_str().unwrap().len() < 60)
                    .map(|row| {
                        let mut raw = json!({"line":row["line"],"text":row["text"],
                            "holder":row["speaker"],"kind":"fact"});
                        if row["text"] == TASTE {
                            raw["kind"] = json!("opinion");
                            raw["personal"] = json!(true);
                        }
                        if row["text"] == RULE {
                            raw["personal"] = json!(true);
                        }
                        raw
                    })
                    .collect();
                let answer = Json(json!({ "claims": claims }).to_string());
                let rows = engine
                    .read(
                        &step,
                        &[Asked {
                            run: &run,
                            answer: &answer,
                        }],
                    )
                    .unwrap();
                write(seat, lease(seat, step, NOW), rows);
                asked.push(run);
            }
        }
    }
    asked
}

fn cx() -> Cx {
    Cx {
        now: NOW,
        utc_offset_min: None,
        deadline: At(4000),
        cancel: Cancel::default(),
    }
}

fn opened(engine: &Engine) -> String {
    let input = OpeningIn {
        owner: owner(),
        session: "opened".into(),
    };
    let notes = block(Plug::<Opening>::at(engine, &input, &cx())).unwrap();
    notes.into_iter().map(|n| n.text).collect()
}

fn asked(engine: &Engine, words: &str) -> String {
    let input = HeardIn {
        owner: owner(),
        session: "asked".into(),
        words: words.into(),
    };
    let notes = block(Plug::<Heard>::at(engine, &input, &cx())).unwrap();
    notes.into_iter().map(|n| n.text).collect()
}

fn texts(seat: &Seat) -> Vec<String> {
    claims(seat).into_iter().map(|(c, _)| c.text).collect()
}

#[test]
fn a_filtered_worker_settles_once_and_keeps_layers_actions_and_provenance() {
    for (filter, action) in [(All, true), (PersonAndActions, true), (PersonOnly, false)] {
        let (_dir, seat) = started();
        let talk = conversation();
        let engine = worker(&seat, &talk, filter, "alpha");
        let requests = settle(&seat, &engine);
        assert_eq!(requests.len(), 1, "{filter:?}");
        let input = &requests[0].input;
        assert_eq!(input.contains(&reply()), filter == All);
        assert_eq!(
            input.contains("Shall I restart Aurora now?"),
            filter != PersonOnly
        );
        assert_eq!(input.contains(ACT), action);

        let kept = claims(&seat);
        assert_eq!(kept.iter().any(|(c, _)| c.text == ACT), action);
        for (claim, from) in &kept {
            let line = &talk.lines[claim.evidence[0]
                .line
                .id
                .split_once('/')
                .unwrap()
                .1
                .parse::<usize>()
                .unwrap()];
            assert_eq!(from.as_slice(), std::slice::from_ref(&line.source));
            let personal = [TASTE, RULE].contains(&claim.text.as_str());
            assert_eq!(claim.layer == Layer::Personal, personal, "{}", claim.text);
        }
        // Another choice does not read settled lines again.
        for other in ExtractSourceFilter::EVERY {
            let engine = worker(&seat, &talk, other, "alpha");
            assert!(settle(&seat, &engine).is_empty(), "{filter:?} {other:?}");
        }
        // Everything said stays searchable, whatever extraction read. What a
        // tool printed returns only as the fact that was drawn from it.
        let engine = worker(&seat, &talk, filter, "alpha");
        assert!(asked(&engine, "What are the quiet places like?").contains("Quiet places are"));
        let engine = worker(&seat, &talk, filter, "alpha");
        let note = asked(&engine, "Aurora restarted");
        assert_eq!(note.contains(ACT), action, "{note}");
        assert!(!note.contains(r#""original":"Aurora restarted"#), "{note}");
    }
}

/// A coding conversation whose tool results outnumber and outweigh its words.
fn coding() -> Stretch {
    let mut lines = vec![What::Said {
        by: By::Person,
        text: PROJECT.into(),
    }];
    for n in 0..150 {
        lines.push(What::Did {
            tool: "shell".into(),
            args: Json("{}".into()),
            how: if n % 2 == 0 { How::Done } else { How::Failed },
            text: format!("drwxr-xr-x@ {n} aurora build port 8123 port build\n").repeat(20),
        });
    }
    lines.push(What::Said {
        by: By::Agent,
        text: "The Aurora port is set in the build file.".into(),
    });
    talk(lines)
}

#[test]
fn tool_output_is_never_recalled_and_does_not_crowd_out_what_was_said() {
    let (_dir, seat) = started();
    let talk = coding();
    let engine = worker(&seat, &talk, ExtractSourceFilter::None, "alpha");
    let note = asked(&engine, "Which port does the Aurora build use?");
    assert!(note.contains(PROJECT), "{note}");
    assert!(note.contains("set in the build file"), "{note}");
    assert!(!note.contains("drwxr"), "{note}");
    assert!(!note.contains("tool:"), "{note}");
}

/// Several turns of work in which searches outnumber everything that was said.
fn searching() -> Stretch {
    let said = |by, text: &str| What::Said {
        by,
        text: text.into(),
    };
    let did = |tool: &str, args: Value, text: String| What::Did {
        tool: tool.into(),
        args: Json(args.to_string()),
        how: How::Done,
        text,
    };
    let mut lines = vec![said(By::Person, TASTE), said(By::Person, PROJECT)];
    for n in 0..40 {
        // Short enough that a model would draw a statement from each.
        let hit = format!("src/port{n}.rs: Aurora build port {n}");
        lines.push(match n % 4 {
            0 => did("grep", json!({"pattern":"port"}), hit),
            1 => did("find", json!({"pattern":"port"}), hit),
            2 => did("read", json!({"path":"src/port.rs"}), hit),
            _ => did("shell", json!({"command":"rg 'port' | head"}), hit),
        });
    }
    lines.push(did(
        "shell",
        json!({"command":"find target"}),
        "target/debug/build/aurora/port.o".into(),
    ));
    lines.push(did("restart", json!({}), ACT.into()));
    lines.push(said(By::Agent, "I moved the Aurora build to port 8123."));
    talk(lines)
}

#[test]
fn searches_are_not_extracted_and_leave_the_places_to_what_was_decided() {
    const QUESTION: &str = "Which port does the Aurora build use?";
    let (_dir, seat) = started();
    let talk = searching();
    let engine = worker(&seat, &talk, ExtractSourceFilter::default(), "alpha");
    let requests = settle(&seat, &engine);
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].input.contains("tool:grep"), "{requests:?}");
    assert!(!requests[0].input.contains("src/port"), "{requests:?}");
    assert!(!requests[0].input.contains("target/debug"), "{requests:?}");
    let mut kept = texts(&seat);
    kept.sort_unstable();
    let moved = "I moved the Aurora build to port 8123.";
    assert_eq!(kept, [ACT, TASTE, moved, PROJECT]);
    let note = asked(&engine, QUESTION);
    assert!(note.contains(PROJECT) && note.contains("I moved the Aurora build"));
    assert!(!note.contains("src/port"), "{note}");

    // An earlier version had drawn a statement from every search.
    let (_dir, seat) = started();
    let old = worker(&seat, &talk, All, "alpha");
    settle(&seat, &old);
    let drawn = texts(&seat);
    assert!(drawn.iter().filter(|t| t.starts_with("src/port")).count() >= 30);
    let engine = worker(&seat, &talk, ExtractSourceFilter::default(), "alpha");
    let before = claims(&seat).len();
    assert!(settle(&seat, &engine).is_empty(), "nothing is read twice");
    assert_eq!(claims(&seat).len(), before, "no record is erased");
    let note = asked(&engine, QUESTION);
    assert!(note.contains(PROJECT) && note.contains("I moved the Aurora build"));
    assert!(!note.contains("src/port"), "{note}");
    assert!(!opened(&engine).contains("src/port"));
}

#[test]
fn a_result_that_this_conversation_still_shows_does_not_come_back_in_other_words() {
    const QUESTION: &str = "Did Aurora restart on port 8123?";
    let (_dir, seat) = started();
    let talk = talk(vec![What::Did {
        tool: "restart".into(),
        args: Json("{}".into()),
        how: How::Done,
        text: ACT.into(),
    }]);
    let engine = worker(&seat, &talk, ExtractSourceFilter::default(), "alpha");
    settle(&seat, &engine);
    assert!(asked(&engine, QUESTION).contains(ACT));
    // Only the start of the result fitted into the request.
    let shown = Quote {
        line: Ref::from(&talk.lines[0].source),
        start: 0,
        end: 6,
    };
    engine.show(&owner(), "asked", &[], std::slice::from_ref(&shown));
    assert_eq!(asked(&engine, QUESTION), "");
    // Another conversation does not show it.
    engine.show(&owner(), "asked", &[], &[]);
    assert!(asked(&engine, QUESTION).contains(ACT));
}

fn heard(engine: &Engine, words: &str) -> Vec<Note> {
    let input = HeardIn {
        owner: owner(),
        session: "asked".into(),
        words: words.into(),
    };
    block(Plug::<Heard>::at(engine, &input, &cx())).unwrap()
}

#[test]
fn a_greeting_or_a_command_brings_nothing_along() {
    let (_dir, seat) = started();
    let said = |by, text: &str| What::Said {
        by,
        text: text.into(),
    };
    let small = ["헬로", "/exit", "여기까지 할게", "안녕!", "뭐하니", "hello"];
    let mut lines: Vec<_> = small.map(|text| said(By::Person, text)).into();
    lines.push(said(By::Agent, "헬로! 무엇을 도와드릴까요?"));
    lines.push(said(By::Person, "헬로 월드 예제는 examples 폴더에 있어"));
    let talk = talk(lines);
    let engine = worker(&seat, &talk, ExtractSourceFilter::None, "alpha");
    for engine in [engine.clone(), engine.with_short_facts()] {
        engine.show(&owner(), "asked", &[], &[]);
        for words in small {
            assert_eq!(heard(&engine, words), [], "{words}");
        }
        let notes = heard(&engine, "헬로 월드 예제가 어디 있지?");
        let text = &notes[0].text;
        assert!(text.contains("examples"), "{text}");
        for words in &small[..5] {
            assert!(!text.contains(&format!("\"{words}\"")), "{text}");
        }
    }
}

#[test]
fn a_fact_is_told_once_until_its_note_is_gone() {
    const QUESTION: &str = "Which port does the Aurora build use?";
    let filler = "The weather was fine all week. ".repeat(100);
    let (_dir, seat) = started();
    let talk = talk(vec![What::Said {
        by: By::Person,
        text: format!("{PROJECT} {filler}Its certificate expires in May. {filler}"),
    }]);
    let engine = worker(&seat, &talk, All, "alpha");
    while let Some(todo) = block(engine.next(&owner(), NOW)).unwrap() {
        match todo {
            Todo::Ready(step, rows) => write(&seat, lease(&seat, step, NOW), rows),
            Todo::Ask(step, runs) => {
                let run = *runs.first;
                // A paraphrase, so no quoted range can stand for it.
                let answer = Json(
                    json!({"claims":[{"line":1,
                        "text":"Aurora builds listen on port 8123.",
                        "holder":owner().person(),"kind":"fact"}]})
                    .to_string(),
                );
                let asked = [Asked {
                    run: &run,
                    answer: &answer,
                }];
                let rows = engine.read(&step, &asked).unwrap();
                write(&seat, lease(&seat, step, NOW), rows);
            }
        }
    }
    let stored = texts(&seat);
    assert_eq!(stored, ["Aurora builds listen on port 8123."]);

    let engine = worker(&seat, &talk, All, "alpha");
    let first = heard(&engine, QUESTION);
    assert_eq!(first.len(), 1);
    // One copy is enough, and only the original says what "uses" the port.
    assert!(first[0].text.contains(PROJECT), "{first:?}");
    assert!(!first[0].text.contains("listen on port"), "{first:?}");
    // Neither the statement nor the rest of its long original comes again.
    for question in [QUESTION, "Is the Aurora port of the build still 8123?"] {
        assert_eq!(heard(&engine, question), [], "{question}");
    }
    // A reopened conversation reads the same from the notes in its journal.
    let resumed = worker(&seat, &talk, All, "alpha");
    resumed.restore(&owner(), "asked", &first);
    assert_eq!(heard(&resumed, QUESTION), []);
    // A new word can still reach the part that was cut.
    let rest = heard(&resumed, "When does the Aurora certificate expire?");
    assert!(rest[0].text.contains("expires in May"), "{rest:?}");
    assert!(!rest[0].text.contains("8123"), "{rest:?}");
    // Shortening takes the notes away, so everything may return.
    resumed.restore(&owner(), "asked", &[]);
    assert_eq!(heard(&resumed, QUESTION), first);
}

#[test]
fn a_running_conversation_can_have_a_smaller_note_than_an_opening() {
    let (_dir, seat) = started();
    let said = |n| What::Said {
        by: By::Person,
        text: format!("Aurora note {n}. {}", "The build uses a port. ".repeat(20)),
    };
    let talk = talk((0..60).map(said).collect());
    let size = |engine: &Engine| asked(engine, "Aurora build port").chars().count();
    let engine = || {
        let limits = Limits {
            items: Some(usize::MAX),
            ..Limits::default()
        };
        worker(&seat, &talk, ExtractSourceFilter::None, "alpha")
            .with_recall_limits(usize::MAX, limits)
    };
    assert!(size(&engine().with_heard_chars(usize::MAX)) > 24_000);
    assert!((4_000..=6_000).contains(&size(&engine())));
    let small = size(&engine().with_heard_chars(12_000));
    assert!((9_000..=12_000).contains(&small), "{small}");
}

#[test]
fn no_extraction_asks_nothing_and_can_be_turned_on_later() {
    let (_dir, seat) = started();
    let talk = conversation();
    let engine = worker(&seat, &talk, ExtractSourceFilter::None, "alpha");
    assert!(settle(&seat, &engine).is_empty());
    assert!(snapshot(&seat).done.is_empty());
    let note = asked(&engine, "Which port does the Aurora build use?");
    assert!(note.contains(PROJECT), "{note}");
    let engine = worker(&seat, &talk, PersonAndActions, "alpha");
    assert_eq!(settle(&seat, &engine).len(), 1);
    assert!(texts(&seat).contains(&PROJECT.to_owned()));
}

#[test]
fn a_talk_with_nothing_to_show_settles_without_a_request() {
    let (_dir, seat) = started();
    let agent = |text: &str| What::Said {
        by: By::Agent,
        text: text.into(),
    };
    let talk = talk(vec![agent("Nightly check."), agent("All is well.")]);
    let engine = worker(&seat, &talk, PersonOnly, "alpha");
    assert!(settle(&seat, &engine).is_empty());
    let after = snapshot(&seat);
    assert_eq!((after.done.len(), after.rows.len()), (1, 1));
    let body: Value = serde_json::from_str(&after.rows[0].proposal.body.0).unwrap();
    assert_eq!(body["reason"], "source_filter");
    // A restart finds the receipt.
    let engine = worker(&seat, &talk, PersonOnly, "alpha");
    assert!(block(engine.next(&owner(), NOW)).unwrap().is_none());
}

#[test]
fn changing_the_filter_midway_neither_skips_nor_repeats_a_line() {
    let (_dir, seat) = started();
    let lines = (0..600)
        .map(|n| What::Said {
            by: if n % 2 == 0 { By::Person } else { By::Agent },
            text: format!("Box {n} holds {n} marbles."),
        })
        .collect();
    let talk = talk(lines);
    let mut seen = Vec::new();
    for filter in [All, PersonAndActions, All] {
        let engine = worker(&seat, &talk, filter, "alpha");
        let (step, run) = forms(&engine, 1).pop().unwrap();
        let input: Value = serde_json::from_str(&run.input).unwrap();
        let new = input["new"].as_array().unwrap();
        seen.extend(new.iter().map(|row| row["text"].clone()));
        let lease = lease(&seat, step, NOW);
        let rows = read(&engine, &lease, &run);
        write(&seat, lease, rows);
    }
    assert!(forms(&worker(&seat, &talk, All, "alpha"), 1).is_empty());
    let expected: Vec<_> = (0..600)
        .map(|n| json!(format!("Box {n} holds {n} marbles.")))
        .collect();
    assert_eq!(seen, expected);
}

#[test]
fn a_receipt_of_an_earlier_division_settles_only_the_lines_it_names() {
    let said = |text: String| What::Said {
        by: By::Person,
        text,
    };
    let log = "2027-01-02T10:00:01Z INFO server: request 812 done\n".repeat(1200);
    let talk = talk(vec![said(log), said(TASTE.into()), said(PROJECT.into())]);
    for filter in [ExtractSourceFilter::default(), All] {
        let (_dir, seat) = started();
        let engine = worker(&seat, &talk, filter, "alpha");
        let (mut step, _) = forms(&engine, 1).pop().unwrap();
        // The log filled the first request then, and the rest had to wait.
        let key = step.key.0.replace("cut2/", "");
        assert!(key != step.key.0 && key.ends_with("batch/0/0"), "{key}");
        step.key.0 = key;
        let body = json!({"ids":[Ref::from(&talk.lines[0].source)],"undrawn":[],
            "context":[],"dropped":[],"partial":null});
        let receipt = Proposal {
            kind: crate::mind::engine::kind::LEFT_OUT.into(),
            body: Json(body.to_string()),
            at: NOW,
            made_from: vec![],
        };
        write(&seat, lease(&seat, step, NOW), vec![receipt]);
        assert_eq!(settle(&seat, &engine).len(), 1);
        assert_eq!(texts(&seat), [TASTE, PROJECT]);
    }
}

#[test]
fn returning_to_a_filter_does_not_reuse_the_receipt_of_another_division() {
    let (_dir, seat) = started();
    // A reply too long for one request ends the first division after one line.
    let lines = (0..600)
        .map(|n| match n {
            1 => What::Said {
                by: By::Agent,
                text: "x".repeat(90_000),
            },
            _ => What::Said {
                by: By::Person,
                text: format!("Box {n} holds {n} marbles."),
            },
        })
        .collect();
    let talk = talk(lines);
    let step = |filter| {
        let engine = worker(&seat, &talk, filter, "alpha");
        let (step, run) = forms(&engine, 1).pop()?;
        let input: Value = serde_json::from_str(&run.input).unwrap();
        let texts: Vec<_> = input["new"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["text"].as_str().unwrap().to_owned())
            .collect();
        let lease = lease(&seat, step, NOW);
        let answer = Json(json!({"claims":[]}).to_string());
        let asked = Asked {
            run: &run,
            answer: &answer,
        };
        let rows = engine.read(lease.step(), &[asked]).unwrap();
        write(&seat, lease, rows);
        Some(texts)
    };
    let mut seen = Vec::new();
    for filter in [All, PersonAndActions, All, PersonAndActions, All] {
        seen.extend(step(filter).unwrap_or_default());
    }
    while let Some(texts) = step(All) {
        seen.extend(texts);
    }
    let boxes: Vec<_> = seen.iter().filter(|t| t.starts_with("Box ")).collect();
    let expected: Vec<_> = (0..600)
        .filter(|n| *n != 1)
        .map(|n| format!("Box {n} holds {n} marbles."))
        .collect();
    assert_eq!(boxes, expected.iter().collect::<Vec<_>>());
}

#[test]
fn a_long_reply_read_in_part_can_finish_under_another_filter() {
    let (_dir, seat) = started();
    let long = |by| What::Said {
        by,
        text: "word ".repeat(30_000),
    };
    let talk = talk(vec![long(By::Agent), long(By::Person)]);
    let engine = worker(&seat, &talk, All, "alpha");
    let (step, run) = forms(&engine, 1).pop().unwrap();
    let lease = lease(&seat, step, NOW);
    let answer = Json(json!({"claims":[]}).to_string());
    let rows = engine
        .read(
            lease.step(),
            &[Asked {
                run: &run,
                answer: &answer,
            }],
        )
        .unwrap();
    write(&seat, lease, rows);
    let engine = worker(&seat, &talk, PersonAndActions, "alpha");
    assert!(!settle(&seat, &engine).is_empty());
    let engine = worker(&seat, &talk, All, "alpha");
    assert!(settle(&seat, &engine).is_empty());
}

/// Store an impression of the person made from these claims.
fn impression(seat: &Arc<Seat>, engine: &Engine, from: &str, text: &str) {
    let ledger = block(engine.ledger(&owner())).unwrap();
    let (seq, parent) = ledger
        .rows
        .iter()
        .filter(|row| row.proposal.kind == crate::mind::engine::kind::CLAIM)
        .map(|row| {
            let claim: Claim = serde_json::from_str(&row.proposal.body.0).unwrap();
            (row.seq, claim)
        })
        .find(|(_, claim)| claim.text == from)
        .unwrap();
    let mut reading = parent;
    reading.kind = crate::mind::claim::Kind::Reading;
    reading.holder = owner().agent().into();
    reading.about = vec![owner().person().into()];
    reading.text = text.into();
    reading.derived_from = vec![Ref::from(&crate::mind::engine::record(seq))];
    let step = ledger.step(&owner(), format!("think/1/{seq}/1"), reading.rests_on());
    let row = crate::mind::engine::ledger::claim_record(&reading);
    write(seat, lease(seat, step, NOW), vec![row]);
}

const CALM: &str = "Nia prefers calm places";
const BRIEF: &str = "Nia values brevity";

/// Everything a conversation can receive without asking for the originals.
fn volunteered(engine: &Engine) -> String {
    let questions = [
        "Did I ask you to answer in one paragraph?",
        "Does Nia value brevity?",
        "Which cafes do I love?",
        "Which port does the Aurora build use?",
    ];
    let personal = block(engine.personal(&owner(), &cx())).unwrap().unwrap();
    let mut all: String = personal.into_iter().map(|one| one.text + "\n").collect();
    all.push_str(&opened(engine));
    all.push_str(&shortened(engine));
    for question in questions {
        all.push_str(&asked(engine, question));
    }
    all
}

fn shortened(engine: &Engine) -> String {
    let input = ShorteningIn {
        owner: owner(),
        session: "later".into(),
    };
    let notes = block(Plug::<Shortening>::at(engine, &input, &cx())).unwrap();
    notes.into_iter().map(|note| note.text).collect()
}

#[test]
fn a_withdrawn_rule_and_what_was_made_from_it_are_never_volunteered() {
    let (_dir, seat) = started();
    let talk = conversation();
    let plain = worker(&seat, &talk, All, "alpha");
    settle(&seat, &plain);
    impression(&seat, &plain, TASTE, CALM);
    impression(&seat, &plain, RULE, BRIEF);

    let withdrawn = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = withdrawn.clone();
    let hosted = || {
        let flag = flag.clone();
        worker(&seat, &talk, All, "alpha").with_withdrawn(move |line| {
            line.id == "alpha/1" && flag.load(std::sync::atomic::Ordering::SeqCst)
        })
    };
    // One engine, so that the answer follows the host between two messages.
    let engine = hosted();
    let before = volunteered(&engine);
    for text in [RULE, BRIEF, TASTE, CALM, PROJECT] {
        assert!(before.contains(text), "{text}: {before}");
    }
    assert!(!opened(&hosted()).contains(RULE));
    // Its words also come along as the line before another hit.
    let near = "Which port does the Aurora build use?";
    assert!(asked(&hosted(), near).contains(RULE));
    assert_eq!(volunteered(&worker(&seat, &talk, All, "alpha")), before);

    withdrawn.store(true, std::sync::atomic::Ordering::SeqCst);
    for session in ["opened", "asked"] {
        engine.restore(&owner(), session, &[]);
    }
    let after = volunteered(&engine);
    for gone in [RULE, "one paragraph", BRIEF] {
        assert!(!after.contains(gone), "{gone}: {after}");
    }
    for text in [TASTE, CALM, PROJECT] {
        assert!(after.contains(text), "{text}: {after}");
    }
    let note = asked(&hosted(), near);
    assert!(note.contains(PROJECT) && !note.contains(RULE), "{note}");
    // A direct search by the person still finds the original words.
    let view = block(engine.recall_view(&owner())).unwrap();
    let rule = Ref {
        id: "alpha/1".into(),
        revision: 1,
    };
    let said = block(view.lines(&owner(), &[rule], 0)).unwrap();
    assert_eq!(said[0].text, RULE);
    assert!(texts(&seat).contains(&RULE.to_owned()));
}

#[test]
fn neither_setting_leaks_a_withdrawn_line_or_another_workspace() {
    for filter in ExtractSourceFilter::EVERY {
        let (_dir, seat) = started();
        let talk = conversation();
        settle(&seat, &worker(&seat, &talk, filter, "alpha"));
        let extracted = filter != ExtractSourceFilter::None;

        let away = worker(&seat, &talk, filter, "beta");
        let note = opened(&away) + &asked(&away, "Aurora port 8123 restart quiet cafes");
        for hidden in ["Aurora", "8123", RULE] {
            assert!(!note.contains(hidden), "{filter:?} {note}");
        }
        assert_eq!(note.contains(TASTE), extracted, "{filter:?} {note}");

        // The taste, the project fact, the reply and the act.
        for line in ["alpha/0", "alpha/2", "alpha/3", "alpha/5"] {
            seat.withdraw(line).unwrap();
        }
        for here in ["alpha", "beta"] {
            let engine = worker(&seat, &talk, filter, here);
            for run in settle(&seat, &engine) {
                assert!(!run.input.contains("8123") && !run.input.contains("cafes"));
            }
            let note = opened(&engine) + &asked(&engine, "Aurora port 8123 restart quiet cafes");
            for gone in ["cafes", "Aurora", "8123", "Quiet places"] {
                assert!(!note.contains(gone), "{filter:?} {here} {note}");
            }
        }
        let left = texts(&seat);
        assert!(!left.iter().any(|t| t == TASTE || t == PROJECT || t == ACT));
        assert_eq!(left.contains(&RULE.to_owned()), extracted);
    }
}

#[test]
fn a_test_run_is_extracted_as_one_line_and_its_output_stays_searchable() {
    let (_dir, seat) = started();
    let output = format!(
        "{}test result: FAILED. 2 failed\n",
        "test harbor_lantern ... ok\n".repeat(3_000)
    );
    let talk = talk(vec![
        What::Said {
            by: By::Person,
            text: PROJECT.into(),
        },
        What::Did {
            tool: "shell".into(),
            args: Json(json!({"command":"cargo test -p aurora"}).to_string()),
            how: How::Failed,
            text: output,
        },
    ]);
    let engine = worker(&seat, &talk, ExtractSourceFilter::default(), "alpha");
    let requests = settle(&seat, &engine);
    assert_eq!(requests.len(), 1);
    let input = &requests[0].input;
    assert!(
        input.contains("cargo test -p aurora → test result: FAILED. 2 failed"),
        "{input}"
    );
    assert!(!input.contains("harbor_lantern"), "{input}");
    let scope = crate::mind::ports::Scope::default();
    let owner = owner();
    let found = engine.view.by_words(&owner, "harbor_lantern", scope, 5);
    let found = block(found).unwrap();
    assert!(!found.is_empty());
}
