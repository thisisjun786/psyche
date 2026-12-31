// SPDX-License-Identifier: AGPL-3.0-only
//! Source filters and the boundary with a host's behavior rules, through the
//! public worker and plugs.
use super::*;
use crate::mind::{
    claim::Layer,
    engine::ExtractSourceFilter::{self, All, PersonAndActions, PersonOnly},
    workspace::{Workspace, WorkspaceScope, Workspaces},
};
use psys_outlets::{
    Cancel,
    outlets::{Cx, Heard, HeardIn, How, Opening, OpeningIn, Plug},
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
                            raw["always"] = json!(true);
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
        // Every original stays searchable, whatever extraction read.
        let engine = worker(&seat, &talk, filter, "alpha");
        assert!(asked(&engine, "Aurora restarted").contains(ACT));
    }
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

#[test]
fn a_host_with_its_own_rules_never_gets_them_from_an_opening_too() {
    let (_dir, seat) = started();
    let talk = conversation();
    let plain = worker(&seat, &talk, All, "alpha");
    settle(&seat, &plain);
    // Interpretations of the person are Moirai's either way.
    let taste = claims(&seat)
        .into_iter()
        .find(|(c, _)| c.text == TASTE)
        .unwrap()
        .0;
    let mut reading = taste;
    reading.kind = crate::mind::claim::Kind::Reading;
    reading.holder = owner().agent().into();
    reading.about = vec![owner().person().into()];
    reading.text = "Nia prefers calm places".into();
    let step = block(plain.ledger(&owner())).unwrap().step(
        &owner(),
        "think/1/taste/1".into(),
        reading.rests_on(),
    );
    let row = crate::mind::engine::ledger::claim_record(&reading);
    write(&seat, lease(&seat, step, NOW), vec![row]);

    let before = opened(&worker(&seat, &talk, All, "alpha"));
    assert!(before.contains(RULE) && before.contains(&reading.text));

    let hosted = worker(&seat, &talk, All, "alpha").with_host_rules();
    let after = opened(&hosted);
    assert!(!after.contains(RULE), "{after}");
    assert!(after.contains(&reading.text), "{after}");
    assert_eq!(hosted.path_counts().opening_omitted, 0);
    // A request stays unless the host keeps it, by the message that made it.
    let said = claims(&seat).into_iter().find(|(c, _)| c.text == RULE);
    let line = SourceRef::from(&said.unwrap().0.evidence[0].line);
    for keeps in [true, false] {
        let line = line.clone();
        let some = worker(&seat, &talk, All, "alpha")
            .with_host_rules_for(move |source| keeps && *source == line);
        assert_eq!(opened(&some).contains(RULE), !keeps);
    }
    // The words stay evidence, and tastes and facts are recalled as before.
    assert!(texts(&seat).contains(&RULE.to_owned()));
    for (question, answer) in [
        ("Which cafes do I love?", TASTE),
        ("Which port does the Aurora build use?", PROJECT),
        ("Did I ask you to answer in one paragraph?", RULE),
    ] {
        let hosted = worker(&seat, &talk, All, "alpha").with_host_rules();
        let note = asked(&hosted, question);
        assert!(note.contains(answer), "{note}");
        let plain = worker(&seat, &talk, All, "alpha");
        assert_eq!(asked(&plain, question), note);
    }
}

#[test]
fn neither_setting_leaks_a_withdrawn_line_or_another_workspace() {
    for filter in ExtractSourceFilter::EVERY {
        let (_dir, seat) = started();
        let talk = conversation();
        settle(&seat, &worker(&seat, &talk, filter, "alpha"));
        let extracted = filter != ExtractSourceFilter::None;

        let away = worker(&seat, &talk, filter, "beta").with_host_rules();
        let note = opened(&away) + &asked(&away, "Aurora port 8123 restart quiet cafes");
        for hidden in ["Aurora", "8123", RULE] {
            assert!(!note.contains(hidden), "{filter:?} {note}");
        }
        assert_eq!(note.contains(TASTE), extracted, "{filter:?} {note}");

        // The taste, the project fact, the reply and the act.
        for line in ["alpha/0", "alpha/2", "alpha/3", "alpha/5"] {
            seat.withdraw(line);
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
