// SPDX-License-Identifier: AGPL-3.0-only
//! Twenty changes and twenty times noise in documents, through the real reading of the folder,
//! the real board and the real way to the judge. Only the judge itself is a script here, so this
//! measures what the sieve does with an answer and never how good the answers of Jev are.
use super::*;
use crate::{declared::documents::Documents, index::owner};
use psys_kit::exclusions::Exclusions;
use psys_outlets::{
    At, Json,
    commit::{Claimed, Commit, Committed},
    judgment::{JudgmentProvider, JudgmentQuestion, JudgmentResponse, ProviderError},
    run::{Asked, CallProfile, Todo, Worker, WorkerError},
};
use psys_world::space::{
    Look, Observer, Protocol, Reality, Space, Surroundings,
    board::{Board, Reader},
};
use std::{
    collections::BTreeSet,
    num::NonZeroUsize,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

/// The same document twice, and whether the second says something else.
struct Sample {
    name: &'static str,
    before: &'static str,
    after: &'static str,
}

const fn sample(name: &'static str, before: &'static str, after: &'static str) -> Sample {
    Sample {
        name,
        before,
        after,
    }
}

const CHANGES: [Sample; 20] = [
    sample(
        "ferry.md",
        "The ferry leaves on Monday.",
        "The ferry leaves on Tuesday.",
    ),
    sample(
        "fee.md",
        "The berth costs 40 euro.",
        "The berth costs 45 euro.",
    ),
    sample("lead.md", "Ada leads the repair.", "Bo leads the repair."),
    sample("launch.md", "Launch: 2 May", "Launch: 9 May"),
    sample("todo.md", "- [ ] Book the crane", "- [x] Book the crane"),
    sample(
        "rule.md",
        "Dogs are allowed on deck.",
        "Dogs are not allowed on deck.",
    ),
    sample("limit.txt", "Load at most 300 kg.", "Load at most 250 kg."),
    sample(
        "plan.md",
        "First the hull.",
        "First the hull.\nThen the mast by Friday.",
    ),
    sample(
        "scope.md",
        "We build the pier and the kiosk.",
        "We build the pier.",
    ),
    sample(
        "phone.txt",
        "Harbor office: 555-0101",
        "Harbor office: 555-0199",
    ),
    sample(
        "rates.csv",
        "day,rate\nMon,3\nTue,4",
        "day,rate\nMon,3\nTue,5",
    ),
    sample(
        "rows.csv",
        "item,state\nrope,ordered",
        "item,state\nrope,lost",
    ),
    sample("temp.md", "Store at 5 degrees.", "Store at -5 degrees."),
    sample(
        "where.md",
        "We meet at the lighthouse.",
        "We meet at the boathouse.",
    ),
    sample(
        "decision.md",
        "Undecided: wood or steel.",
        "Decided: steel.",
    ),
    sample(
        "opinion.md",
        "The client likes the draft.",
        "The client rejects the draft.",
    ),
    sample("deadline.md", "No deadline yet.", "The deadline is 1 June."),
    sample(
        "stopped.md",
        "Saved at 09:00\nThe test runs.",
        "Saved at 09:30\nThe test failed.",
    ),
    sample("korean.md", "회의는 월요일이다.", "회의는 화요일이다."),
    sample("struck.md", "Keep the old buoy.", "~~Keep the old buoy.~~"),
];

const NOISE: [Sample; 20] = [
    // Another layout.
    sample(
        "wrap.md",
        "The crane swings\nto the left.",
        "The crane swings to the left.",
    ),
    sample("marks.md", "- Rope\n- Paint", "* Rope\n* Paint"),
    sample("bold.md", "Bring the rope.", "Bring the **rope**."),
    sample("head.md", "# Crew\nAda, Bo", "Crew\n====\n\nAda, Bo"),
    sample(
        "table.md",
        "| Day | Berth |\n|---|---|\n| Mon | 4 |",
        "| Day  | Berth |\n|:----|------:|\n| Mon  |     4 |",
    ),
    sample("ends.txt", "One.\r\nTwo.\r\n", "One.\nTwo."),
    sample("space.md", "Sand the deck.", "\n\nSand   the deck.  \n"),
    // What a tool writes by itself.
    sample(
        "saved.md",
        "Saved at 09:00\nBring the rope.",
        "Saved at 09:30\nBring the rope.",
    ),
    sample(
        "built.txt",
        "Build 118\nAll parts fit.",
        "Build 119\nAll parts fit.",
    ),
    sample(
        "toc.md",
        "Page 2: Sails\nSails are in the loft.",
        "Page 3: Sails\nSails are in the loft.",
    ),
    sample(
        "stamp.html",
        "<p>Generated 2026-12-30</p><p>Open daily.</p>",
        "<p>Generated 2026-12-31</p><p>Open daily.</p>",
    ),
    sample(
        "rev.md",
        "Revision a41f\nThe mast is oak.",
        "Revision b77c\nThe mast is oak.",
    ),
    sample(
        "printed.txt",
        "Printed by Ada\nTide table 7",
        "Printed by Bo\nTide table 7",
    ),
    sample(
        "words.md",
        "412 words\nThe hull is dry.",
        "413 words\nThe hull is dry.",
    ),
    // The same said in another way.
    sample("typo.md", "The anchr is clean.", "The anchor is clean."),
    sample(
        "order.md",
        "We need rope and paint.",
        "We need paint and rope.",
    ),
    sample(
        "say.md",
        "The dock is closed on Sunday.",
        "On Sunday the dock is closed.",
    ),
    sample("short.md", "It is not open.", "It isn't open."),
    sample(
        "polite.md",
        "Please lock the shed.",
        "Kindly lock the shed.",
    ),
    sample("korean.txt", "창고를 잠근다.", "창고를 잠급니다."),
];

/// What the judge does in one round.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Says {
    /// The truth about each sample, as a good judge would tell it.
    Truth,
    /// Noise, but not surely.
    Doubt,
    /// It is away.
    Nothing,
}

struct Script {
    says: Says,
    asked: Arc<AtomicUsize>,
}

impl JudgmentProvider for Script {
    fn model_path(&self) -> &str {
        "script"
    }
    fn batch_cap(&self) -> NonZeroUsize {
        NonZeroUsize::MAX
    }
    fn send<'a>(
        &'a self,
        questions: &'a [JudgmentQuestion],
        _: &'a Cancel,
    ) -> BoxFuture<'a, JudgmentResponse> {
        self.asked.fetch_add(questions.len(), Ordering::Relaxed);
        let titled = |sample: &Sample, prompt: &str| {
            let title = sample.name.rsplit_once('.').unwrap().0;
            prompt.contains(&format!("\"title\":\"{title}\""))
                && sample.after.lines().any(|line| prompt.contains(line))
        };
        let answer = |question: &JudgmentQuestion| {
            let noise = NOISE.iter().any(|one| titled(one, &question.prompt));
            let yes = match (self.says, noise) {
                (Says::Doubt, _) => 0.3,
                (_, true) => 0.02,
                (_, false) => 0.98,
            };
            (question.id, Judgment::Noul { yes })
        };
        let answers = match self.says {
            Says::Nothing => Err(ProviderError::Transient),
            _ => Ok(questions.iter().map(answer).collect()),
        };
        Box::pin(async move {
            JudgmentResponse {
                answers,
                usage: None,
                provenance: Default::default(),
            }
        })
    }
}

struct Nothing;
impl Surroundings for Nothing {
    fn look(&self, _: At) -> BoxFuture<'_, Result<Look, WorkerError>> {
        Box::pin(async { Ok(Look::Nothing) })
    }
    fn expected(&self, _: At) -> Option<At> {
        None
    }
}

/// How a round came out. The two never make one number, because they cost differently.
#[derive(Debug, PartialEq)]
struct Score {
    missed_changes: Vec<&'static str>,
    passed_noise: Vec<&'static str>,
    judged: usize,
}

/// Takes every step there is, and returns the titles that the writing model was shown.
async fn work(seat: &dyn Commit, board: &Board, now: At) -> BTreeSet<String> {
    let mut read = BTreeSet::new();
    while let Some(todo) = board.next(&owner(), now).await.unwrap() {
        let (Todo::Ready(step, _) | Todo::Ask(step, _)) = &todo;
        let step = step.clone();
        let claim = seat.claim(step.clone(), now, 1_000, 3).await.unwrap();
        let Claimed::Yours(claim) = claim else {
            panic!("{claim:?}")
        };
        let proposals = match todo {
            Todo::Ready(_, proposals) => proposals,
            Todo::Ask(_, runs) => {
                let run = &runs.first;
                let input: serde_json::Value = serde_json::from_str(&run.input).unwrap();
                read.insert(input["address"].as_str().unwrap().to_owned());
                let answer = r#"{"topic":"t","gist":"g","facts":[],"research":null,"news":true}"#;
                let answer = Json(answer.into());
                let asked = Asked {
                    run,
                    answer: &answer,
                };
                board.read(&step, &[asked]).unwrap()
            }
        };
        let done = seat.commit(claim, proposals).await.unwrap();
        assert!(matches!(done, Committed::Written(_)), "{done:?}");
    }
    read
}

async fn round(says: Option<Says>) -> Score {
    let dir = tempfile::tempdir().unwrap();
    let (folder, home) = (dir.path().join("work"), dir.path().join("home"));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let seat: Arc<dyn Commit> = Arc::new(crate::seat::open(dir.path().join("seat")).unwrap());
    let space = Space::new("watch", Reality::Real, Protocol::Observe).unwrap();
    seat.start(&space.engine()).await.unwrap();
    let exclusions = Exclusions::open_with_log(&home, &owner(), None).unwrap();
    let documents = Arc::new(Documents::new(&folder, exclusions));
    let watch = Observer::new(space.clone(), owner(), seat.clone(), Arc::new(Nothing)).unwrap();
    let profile = CallProfile::new("small", "none");
    let board = Board::new(
        space.clone(),
        owner(),
        seat.clone(),
        watch,
        documents,
        profile,
    );
    let mut board = board.unwrap();
    let asked = Arc::<AtomicUsize>::default();
    if let Some(says) = says {
        board = board.with_sieve(Arc::new(Sifter(Judge::Model {
            judge: Arc::new(Script {
                says,
                asked: asked.clone(),
            }),
            seat: seat.clone(),
            owner: owner(),
            witness: None,
        })));
    }
    let samples = || CHANGES.iter().chain(&NOISE);
    let now = psys_model::Clock::now(&crate::live::Wall);
    // Long past the time in which somebody may still be writing.
    let later = |n: u64| At(now.0 + n * 60_000);
    assert!(work(seat.as_ref(), &board, later(1)).await.is_empty());
    let write = |root: &Path, text: fn(&Sample) -> &'static str| {
        for sample in samples() {
            std::fs::write(root.join(sample.name), text(sample)).unwrap();
        }
    };
    write(&folder, |sample| sample.before);
    let first = work(seat.as_ref(), &board, later(2)).await;
    assert_eq!(first.len(), 40, "every new document is read");
    write(&folder, |sample| sample.after);
    let read = work(seat.as_ref(), &board, later(3)).await;
    let reader = Reader::new(space, owner(), seat);
    let open = reader.pinned().await.unwrap();
    assert!(open.iter().all(|one| one.grasp.is_some()));
    let named = |samples: &[Sample], read_ones: bool| {
        let fits = samples
            .iter()
            .filter(|one| read.contains(one.name) == read_ones);
        fits.map(|one| one.name).collect()
    };
    Score {
        missed_changes: named(&CHANGES, false),
        passed_noise: named(&NOISE, true),
        judged: asked.load(Ordering::Relaxed),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_judge_takes_out_noise_and_no_change_is_ever_missed() {
    let rounds = [
        None,
        Some(Says::Truth),
        Some(Says::Nothing),
        Some(Says::Doubt),
    ];
    let rounds = rounds.map(|says| tokio::spawn(round(says)));
    let [alone, sifted, away, unsure] = rounds;
    let (alone, sifted) = (alone.await.unwrap(), sifted.await.unwrap());
    // Without a judge only another layout is known for noise.
    println!("no judge: {alone:?}");
    assert!(alone.missed_changes.is_empty());
    assert_eq!((alone.passed_noise.len(), alone.judged), (13, 0));

    println!("scripted judge that is always right: {sifted:?}");
    let all = Score {
        missed_changes: vec![],
        passed_noise: vec![],
        judged: 33,
    };
    assert_eq!(sifted, all);

    // One that is away or unsure changes nothing.
    for (says, score) in [("away", away), ("unsure", unsure)] {
        let score = score.await.unwrap();
        println!("{says}: {score:?}");
        assert!(score.missed_changes.is_empty());
        assert_eq!(score.passed_noise, alone.passed_noise, "{says}");
        assert!(score.judged >= 33);
    }
}
