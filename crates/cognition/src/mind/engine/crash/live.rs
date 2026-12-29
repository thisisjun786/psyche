// SPDX-License-Identifier: AGPL-3.0-only
//! Standalone integration test (see live.sh). The engine crate cannot depend
//! on either host. Use an isolated, empty PostgreSQL cluster.
mod erasure;
mod joint;
#[path = "shared.rs"]
mod shared;
use psyche_cognition::mind::{
    claim::{Claim, Kind, Moment, Quote, Ref, Span},
    edit::{Correction, Edits},
    engine::{Engine, NAME, kind},
    recall::MemoryView,
};
use psyche_outlets::{
    At, BoxFuture, Cancel, Json, Owner,
    commit::{Claimed, Commit, Committed, Proposal, Step, StepKey, Unsure},
    outlets::{Cx, Heard, HeardIn, Plug, SourceRef},
    past::{By, Line, Past, Stretch, What},
    run::{Asked, Todo, Worker},
};
use psyche_runtime::drive::seat::FileSeat;
use psyche_seat_pg::PostgresSeat;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

const SECRET: &str = "forgottenOrchid748";
const OLD: &str = "I live in Oslo.";
struct Talk(Stretch);

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

fn talk(id: &str, words: &str) -> Talk {
    Talk(Stretch {
        source: source(&format!("talk-{id}")),
        session: "s".into(),
        lines: vec![Line {
            source: source(id),
            of: None,
            utc_offset_min: None,
            at: At(5),
            what: What::Said {
                by: By::Person,
                text: words.into(),
            },
        }],
    })
}

impl Past for Talk {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async move { Ok(vec![(self.0.source.clone(), At(5))]) })
    }
    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        id: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move { Ok((id == &self.0.source).then(|| self.0.clone())) })
    }
}

fn barrier(name: &str) {
    fs::File::create_new(name).unwrap();
    std::io::stdin().read_exact(&mut [0]).unwrap();
}

async fn drive(pg: bool) {
    let seat: Arc<dyn Commit> = if pg {
        let config = env::var("PG_TEST")
            .unwrap()
            .parse::<tokio_postgres::Config>()
            .unwrap();
        Arc::new(PostgresSeat::open(config, "test").await.unwrap())
    } else {
        Arc::new(FileSeat::open("journal").unwrap())
    };
    let owner = Owner::new("app", "Ada", "agent").unwrap();
    let edit = Edits(seat.clone());
    let mut past = talk("kept", OLD);
    past.0.source.revision = 2;
    let view = Arc::new(MemoryView::default());
    let engine = Engine::new(seat.clone(), Arc::new(past), view.clone(), "test".into());
    let rows = seat.done(NAME, &owner, 0, 50).await.unwrap();
    if rows.is_empty() {
        seat.start(NAME).await.unwrap();
        let ids = ["kept", "removed"].map(|id| Ref::from(&source(id)));
        let claim = Claim {
            confidence: None,
            visibility: Default::default(),
            layer: Default::default(),
            revision_state: None,
            kind: Kind::Fact,
            holder: "Ada".into(),
            origin: None,
            text: format!("{OLD} {SECRET}"),
            relation: None,
            about: vec![],
            held: Span::default(),
            said_at: Some(Moment(1)),
            utc_offset_min: None,
            held_utc_offset_min: None,
            learned_at: Moment(1),
            fiction: false,
            always: false,
            evidence: ids
                .iter()
                .map(|line| Quote {
                    line: line.clone(),
                    start: 0,
                    end: 4,
                })
                .collect(),
            derived_from: vec![],
            replaces: None,
        };
        let step = Step {
            owner: owner.clone(),
            engine: NAME.into(),
            key: StepKey("form/1/talk-kept/1/0".into()),
            basis: claim.rests_on(),
            seen: None,
        };
        let Claimed::Yours(c) = seat.claim(step, At(1), 100, 3).await.unwrap() else {
            panic!()
        };
        let rows = vec![
            Proposal {
                kind: kind::CLAIM.into(),
                at: At(1),
                made_from: claim.rests_on(),
                body: Json(json!(claim).to_string()),
            },
            Proposal {
                kind: kind::LEFT_OUT.into(),
                at: At(1),
                made_from: vec![],
                body: Json(json!({"ids":ids,"joint":[ids]}).to_string()),
            },
        ];
        assert_eq!(
            seat.commit(c, rows).await.unwrap(),
            Committed::Written(vec![1, 2])
        );
        barrier("original");
    }
    if rows.len() < 3 {
        let new = talk("new", "서울");
        assert_eq!(
            edit.correct(
                &owner,
                &new,
                Correction {
                    seq: 1,
                    seen: 2,
                    stretch: &new.0.source,
                    held: None,
                    now: At(10)
                }
            )
            .await
            .unwrap(),
            3
        );
        barrier("corrected");
    }
    if seat.fallen(&[source("removed")]).await.unwrap().is_empty() {
        if pg {
            let cfg = env::var("PG_TEST").unwrap().parse().unwrap();
            PostgresSeat::open(cfg, "test")
                .await
                .unwrap()
                .withdraw("removed")
                .await
                .unwrap();
        } else {
            FileSeat::open("journal")
                .unwrap()
                .withdraw("removed")
                .unwrap();
        }
        barrier("withdrawn");
    }
    engine.follow(&owner, &Cancel::default()).await.unwrap();
    let listing = edit.list(&owner, &*view, 0).await.unwrap();
    if rows.len() == 4 {
        assert_eq!(listing.claims[1].undecided, [3]);
        let notes = Plug::<Heard>::at(
            &engine,
            &HeardIn {
                owner: owner.clone(),
                session: "new".into(),
                words: "Oslo".into(),
            },
            &Cx {
                now: At(50),
                utc_offset_min: None,
                deadline: At(5000),
                cancel: Cancel::default(),
            },
        )
        .await
        .unwrap();
        let data: Value = serde_json::from_str(&notes[0].text).unwrap();
        assert!(
            data["memory_data"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["undecided"].as_array().is_some_and(|a| a.len() == 2)),
            "{data}"
        );
    }
    let Some(Todo::Ask(step, runs)) = engine.next(&owner, At(50)).await.unwrap() else {
        assert_eq!(rows.len(), 5);
        assert_eq!(listing.claims[1].replaced_by, Some(3));
        assert!(listing.claims.iter().all(|r| r.undecided.is_empty()));
        let records = seat.read(NAME, &owner, 0, 30).await.unwrap();
        assert_eq!(
            records
                .iter()
                .filter(|r| r.proposal.kind == "mind_link")
                .count(),
            2
        );
        return;
    };
    let draw = step.key.0.contains("/again/");
    assert!(!runs.first.input.contains(SECRET));
    let phase = if draw { "draw" } else { "compare" };
    if !Path::new(&format!("{phase}-selected")).exists() {
        barrier(&format!("{phase}-selected"));
    }
    let answer = if draw {
        json!({"claims":[{"line":1,"kind":"fact","holder":"Ada","text":OLD}]})
    } else {
        assert_eq!(runs.first.label, "moirai_period");
        json!({"answers":[{"id":0,"decision":"corrected","correction":"서울"}],"through":0,"others":"compatible"})
    };
    let now = At(if Path::new(&format!("{phase}-decoded")).exists() {
        3000
    } else if Path::new(&format!("{phase}-answered")).exists() {
        2000
    } else if Path::new(&format!("{phase}-leased")).exists() {
        1000
    } else {
        50
    });
    let Claimed::Yours(c) = seat.claim(step.clone(), now, 100, 8).await.unwrap() else {
        panic!()
    };
    if now == At(50) {
        barrier(&format!("{phase}-leased"));
    }
    if now == At(1000) {
        barrier(&format!("{phase}-answered"));
    }
    let proposals = engine
        .read(
            &step,
            &[Asked {
                run: &runs.first,
                answer: &Json(answer.to_string()),
            }],
        )
        .unwrap();
    if !Path::new(&format!("{phase}-decoded")).exists() {
        barrier(&format!("{phase}-decoded"));
    }
    assert!(matches!(
        seat.commit(c, proposals).await.unwrap(),
        Committed::Written(_)
    ));
    barrier(&format!("{phase}-written"));
}

fn main() {
    let mode = env::args().nth(1);
    if mode.as_deref() == Some("--joint") {
        let mut passed = true;
        for seat in ["joint-file", "joint-pg"] {
            let status = Command::new(env::current_exe().unwrap())
                .arg(seat)
                .status()
                .unwrap();
            println!("{seat}: {status}");
            passed &= status.success();
        }
        assert!(passed);
        return;
    }
    if let Some(seat) = mode.as_deref().filter(|s| *s != "--measure") {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                match seat {
                    "joint-file" | "joint-pg" => erasure::run(seat).await,
                    "load" | "read" => shared::run(seat).await,
                    "pg" | "file" => drive(seat == "pg").await,
                    _ => panic!("unexpected argument"),
                }
            });
        return;
    }
    for seat in ["pg", "file"] {
        fs::create_dir(seat).unwrap();
        for cut in [
            "original",
            "corrected",
            "withdrawn",
            "draw-selected",
            "draw-leased",
            "draw-answered",
            "draw-decoded",
            "draw-written",
            "compare-selected",
            "compare-leased",
            "compare-answered",
            "compare-decoded",
            "compare-written",
        ] {
            let mut child = Command::new(env::current_exe().unwrap())
                .arg(seat)
                .current_dir(seat)
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let start = Instant::now();
            while !Path::new(seat).join(cut).exists() {
                assert!(child.try_wait().unwrap().is_none(), "{seat} {cut}");
                if start.elapsed() > Duration::from_secs(15) {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("{seat} {cut}");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            child.kill().unwrap();
            assert_eq!(
                std::os::unix::process::ExitStatusExt::signal(&child.wait().unwrap()),
                Some(9)
            );
            let bytes = if seat == "pg" {
                let dump = Command::new("pg_dump")
                    .args(["--data-only", "--schema=psyche_seat"])
                    .output()
                    .unwrap();
                assert!(dump.status.success());
                dump.stdout
            } else {
                fs::read("file/journal").unwrap()
            };
            assert_eq!(
                bytes.windows(SECRET.len()).any(|s| s == SECRET.as_bytes()),
                matches!(cut, "original" | "corrected")
            );
            println!("{seat} {cut} killed and checked");
            if mode.is_some() && cut == "draw-written" {
                for phase in ["load", "read"] {
                    assert!(
                        Command::new(env::current_exe().unwrap())
                            .arg(phase)
                            .status()
                            .unwrap()
                            .success()
                    );
                }
                return;
            }
        }
        assert!(
            Command::new(env::current_exe().unwrap())
                .arg(seat)
                .current_dir(seat)
                .status()
                .unwrap()
                .success()
        );
    }
}
