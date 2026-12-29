// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};
// Test alternative. One script supplies a fact, a second interprets it for
// the participant. No extra private runs or experimental tools are enabled.
pub(super) fn two_calls(s: &Step, m: crate::draw::Material<'_>) -> Result<Proposal, WorkerError> {
    let fact = |phase: Phase| match phase {
        Phase::Beat => "A chart lay open.",
        Phase::Views => "Both noticed the ink.",
        Phase::Entry => "The chart dried.",
        Phase::Summary => "The chart was filed.",
        Phase::Open => panic!("opening needs no script"),
    };
    let interpret = |event: &str| match m.slot.phase {
        Phase::Beat => ("world_event", serde_json::json!({"event":event})),
        Phase::Views => {
            let mut views: serde_json::Value = serde_json::from_str(&answer(s).0).unwrap();
            views["summary"] = event.into();
            (
                "world_views",
                serde_json::json!(
                    crate::draw::Exchange::checked(&views.to_string(), ["kite", "reed"]).unwrap()
                ),
            )
        }
        Phase::Entry | Phase::Summary => {
            let kind = if m.slot.phase == Phase::Entry {
                "world_day"
            } else {
                "world_day_close"
            };
            (
                kind,
                serde_json::json!({"cause":"archive","summary":event,"detail":format!("I noticed this. {event}")}),
            )
        }
        Phase::Open => panic!(),
    };
    let (kind, body) = interpret(fact(m.slot.phase));
    Ok(Proposal {
        kind: kind.into(),
        body: Json(body.to_string()),
        at: m.slot.at,
        made_from: s.basis.clone(),
    })
}

fn stop_here() -> ! {
    println!("at-boundary");
    std::io::stdout().flush().unwrap();
    loop {
        std::thread::park();
    }
}

#[test]
fn killed_workers_resume_every_transition_once() {
    if let Some(path) = std::env::var_os("WORLD_TEST_CHILD") {
        let seat = Seat(path.into());
        let todo = next(&seat);
        let c = claim(&seat, &todo, 0);
        let boundary = std::env::var("WORLD_TEST_PHASE").unwrap();
        if boundary == "claimed" {
            stop_here();
        }
        let p = propose(&seat, todo);
        if boundary == "answered" {
            stop_here();
        }
        assert!(matches!(
            block(seat.commit(c, p)).unwrap(),
            Committed::Written(_)
        ));
        stop_here();
    }
    for strategy in ["one", "two"] {
        for boundary in ["claimed", "answered", "written"] {
            let mut p = Place::new();
            p.1.0.push(strategy);
            std::fs::create_dir(&p.1.0).unwrap();
            block(p.1.start("world")).unwrap();
            for seq in 1..=6 {
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "draw::tests::recovery::killed_workers_resume_every_transition_once",
                        "--nocapture",
                    ])
                    .env("WORLD_TEST_CHILD", &p.1.0)
                    .env("WORLD_TEST_PHASE", boundary)
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                let reached = BufReader::new(child.stdout.take().unwrap())
                    .lines()
                    .any(|line| line.unwrap().contains("at-boundary"));
                assert!(reached, "worker exited before {boundary}");
                child.kill().unwrap();
                let status = child.wait().unwrap();
                assert!(!status.success());
                let rows = block(p.1.done("world", &owner(), 0, 99)).unwrap();
                assert_eq!(rows.len(), seq - usize::from(boundary != "written"));
                if boundary != "written" {
                    assert_eq!(advance(&p.1, 11), u64::try_from(seq).unwrap());
                }
                println!("{strategy} {boundary} {seq}: {status}");
            }
            let records = block(p.1.read("world", &owner(), 0, 99)).unwrap();
            assert_eq!(records[4].key.0, "day/reed/named/watch/54000000");
            assert_eq!(records[5].key.0, "day/reed/named/watch/close");
            if strategy == "one" {
                let posts: Vec<_> = records
                    .iter()
                    .filter_map(|r| {
                        let v: serde_json::Value =
                            serde_json::from_str(&r.proposal.body.0).unwrap();
                        (!v["post"].is_null()).then_some((r.seq, v["post"].clone()))
                    })
                    .collect();
                assert_eq!(
                    posts,
                    [(
                        5,
                        serde_json::json!({"who":"reed","posted_at":54000000,"text":"A recovered tide mark."})
                    )]
                );
            }
            assert_eq!(
                records
                    .iter()
                    .map(|r| r.proposal.kind.as_str())
                    .collect::<Vec<_>>(),
                [
                    "world_open",
                    "world_event",
                    "world_event",
                    "world_views",
                    "world_day",
                    "world_day_close"
                ]
            );
            assert!(block(world(&p.1).next(&owner(), END)).unwrap().is_none());
        }
    }
}
