// SPDX-License-Identifier: AGPL-3.0-only
//! Two real folders, their recorded sessions and one seat. Every step opens
//! the engine again, as a restarted program does.
use super::*;
use psys_cognition::{
    mind::{claim::Layer, engine::Engine, recall::MemoryView},
    moirai::Remember,
};
use psys_outlets::{
    Cancel, Json,
    commit::{Claimed, Commit, Committed, RecordReader},
    outlets::{Cx, Heard, HeardIn, Opening, OpeningIn, Outlet, Plug},
    past::{By, Line, What},
    run::{Asked, Todo, Worker},
    seat::SourceSeat,
};
use psys_runtime::drive::seat::FileSeat;
use psys_session_journal::Session;
use psys_types::{At, Delivery, Entry, Message, MessageId, RunId, SourceRef};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

mod village;

const HABIT: &str = "I prefer commit messages in the imperative mood.";
const FACT: &str = "The billing service commit queue listens on port 4711.";
const QUESTION: &str = "What about commit messages and the billing service queue?";

struct Bench {
    dir: tempfile::TempDir,
    db: Sessions,
    owner: Owner,
}

impl Bench {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["project_alpha", "project_beta", "sessions"] {
            std::fs::create_dir(dir.path().join(folder)).unwrap();
        }
        Self {
            db: Sessions::at(dir.path().join("sessions")),
            owner: crate::index::owner(),
            dir,
        }
    }

    fn folder(&self, name: &str) -> PathBuf {
        self.dir.path().join(name).canonicalize().unwrap()
    }

    fn seat(&self) -> Arc<FileSeat> {
        Arc::new(FileSeat::open(self.dir.path().join("sessions/engines.json")).unwrap())
    }

    /// Record one finished conversation, and return the person's lines.
    async fn talk(&self, folder: &Path, name: &str, texts: &[&str]) -> Vec<Line> {
        let key = crate::index::session(&self.owner, name);
        let gate = crate::hands::gate();
        let store = crate::live::locked(self.db.create(&key).unwrap());
        let mut session = Session::open(key.clone(), RunId(1), &gate, store)
            .await
            .unwrap();
        let mut opening = crate::live::talks::opening(&key);
        if let Entry::Opened(opening) = &mut opening {
            opening.grant.folder = folder.to_str().unwrap().into();
        }
        let mut items = vec![opening];
        for (id, text) in (1..).zip(texts) {
            let words = Message {
                id: MessageId(id),
                delivery: Delivery::Immediate,
                text: (*text).into(),
                files: vec![],
                speaker: None,
            };
            items.extend([Entry::Words(words), Entry::Placed(MessageId(id))]);
        }
        items.push(Entry::Ended {
            why: "Answer".into(),
            answer: None,
        });
        session.record_batch(items).await.unwrap();
        let entries = self.db.entries(&key).unwrap();
        let words = entries.items.iter().filter_map(|item| match &item.event {
            Entry::Words(words) => Some(Line {
                source: psys_kit::evidence::source(&key, item, &[]),
                of: None,
                at: item.at,
                utc_offset_min: None,
                what: What::Said {
                    by: By::Person,
                    text: words.text.clone(),
                },
            }),
            _ => None,
        });
        words.collect()
    }

    fn engine(&self, folder: &Path) -> Engine {
        crate::live::memory_engine(
            self.seat(),
            Arc::new(self.db.clone()),
            Arc::new(MemoryView::default()),
            "fixture".into(),
        )
        .with_workspace(scope(&self.db, folder.to_str().unwrap(), None).unwrap())
    }

    /// Extract every ended conversation. The scripted model labels the habit.
    async fn learn(&self, folder: &Path) {
        let seat = self.seat();
        seat.start("moirai").await.unwrap();
        let engine = self.engine(folder);
        while let Some(todo) = engine.next(&self.owner, At(1)).await.unwrap() {
            let (step, proposals) = match todo {
                Todo::Ready(step, proposals) => (step, proposals),
                Todo::Ask(step, runs) => {
                    let answers: Vec<_> = runs.iter().map(|run| extracted(&run.input)).collect();
                    let asked: Vec<_> = runs
                        .iter()
                        .zip(&answers)
                        .map(|(run, answer)| Asked { run, answer })
                        .collect();
                    let read = engine.read(&step, &asked).unwrap();
                    (step, read)
                }
            };
            let Claimed::Yours(claim) = seat.claim(step, At(1), 100, 3).await.unwrap() else {
                panic!("extraction step is taken");
            };
            let written = seat.commit(claim, proposals).await.unwrap();
            assert!(matches!(written, Committed::Written(_)));
        }
    }

    /// What a new session in this folder is given, at its start and for the
    /// question.
    async fn recalled(&self, folder: &Path) -> String {
        let engine = self.engine(folder);
        let now = At(u64::MAX / 4);
        let cx = Cx {
            now,
            deadline: At(now.0 + Heard::LIMIT_MS),
            cancel: Cancel::default(),
            utc_offset_min: None,
        };
        let opening = OpeningIn {
            owner: self.owner.clone(),
            session: "new".into(),
        };
        let heard = HeardIn {
            owner: self.owner.clone(),
            session: "new".into(),
            words: QUESTION.into(),
        };
        let mut notes = Plug::<Opening>::at(&engine, &opening, &cx).await.unwrap();
        notes.extend(Plug::<Heard>::at(&engine, &heard, &cx).await.unwrap());
        notes.into_iter().map(|note| note.text).collect()
    }

    /// Withdraw as `/forget` does: in the journal and in the seat.
    async fn forget(&self, name: &str, source: &SourceRef) {
        let key = crate::index::session(&self.owner, name);
        let gate = crate::hands::gate();
        let store = self.db.resume(&key).unwrap();
        let mut session = Session::open(key, RunId(1), &gate, store).await.unwrap();
        let seq = session
            .items()
            .unwrap()
            .iter()
            .find(|item| session.line_source(item, 0) == *source)
            .unwrap()
            .seq;
        psys_runtime::forget_message(&mut session, self.seat().as_ref(), seq)
            .await
            .unwrap();
    }
}

fn extracted(input: &str) -> Json {
    let input: Value = serde_json::from_str(input).unwrap();
    let claims: Vec<_> = input["new"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| {
            let mut claim = json!({"line":line["line"],"text":line["text"],
                "holder":line["speaker"],"kind":"fact"});
            let own = line["text"].as_str().unwrap().starts_with("I ");
            if own {
                claim["kind"] = json!("opinion");
                claim["personal"] = json!(true);
            }
            claim
        })
        .collect();
    Json(json!({ "claims": claims }).to_string())
}

fn check(note: &str, habit: bool, fact: bool) {
    assert_eq!(note.contains(HABIT), habit, "habit: {note}");
    assert_eq!(note.contains("4711"), fact, "project fact: {note}");
}

#[tokio::test]
async fn habits_follow_the_person_and_project_facts_stay_in_their_folder() {
    let bench = Bench::new();
    let [alpha, beta] = ["project_alpha", "project_beta"].map(|name| bench.folder(name));
    let lines = bench.talk(&alpha, "first", &[HABIT, FACT]).await;
    // Before anything is extracted, original words stay in their folder.
    check(&bench.recalled(&alpha).await, true, true);
    check(&bench.recalled(&beta).await, false, false);

    // The background work of any folder reads every conversation.
    bench.learn(&beta).await;
    check(&bench.recalled(&beta).await, true, false);
    check(&bench.recalled(&alpha).await, true, true);

    // Work elsewhere changes nothing for the first folder.
    let other = "The billing service here has no queue.";
    bench.talk(&beta, "second", &[other]).await;
    bench.learn(&alpha).await;
    let back = bench.recalled(&alpha).await;
    check(&back, true, true);
    assert!(!back.contains(other));
    assert!(bench.recalled(&beta).await.contains(other));

    // Forgetting a habit removes it everywhere, and only it.
    bench.forget("first", &lines[0].source).await;
    check(&bench.recalled(&alpha).await, false, true);
    check(&bench.recalled(&beta).await, false, false);
    bench.forget("first", &lines[1].source).await;
    check(&bench.recalled(&alpha).await, false, false);
    check(&bench.recalled(&beta).await, false, false);
    bench.learn(&beta).await;
    check(&bench.recalled(&beta).await, false, false);
}

/// An earlier version told every folder apart, and its conversations recorded
/// only the folder. They join their project without a change to them.
#[tokio::test]
async fn a_worktree_and_a_subfolder_read_what_was_said_in_the_project() {
    let bench = Bench::new();
    let [alpha, beta] = ["project_alpha", "project_beta"].map(|name| bench.folder(name));
    let own = alpha.join(".git/worktrees/side");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::create_dir_all(alpha.join("src")).unwrap();
    let side = bench.dir.path().join("side");
    std::fs::create_dir(&side).unwrap();
    std::fs::write(own.join("commondir"), "../..\n").unwrap();
    std::fs::write(side.join(".git"), format!("gitdir: {}\n", own.display())).unwrap();
    bench.talk(&side, "first", &[HABIT, FACT]).await;
    for folder in [&alpha, &alpha.join("src"), &side] {
        check(&bench.recalled(folder).await, true, true);
    }
    check(&bench.recalled(&beta).await, false, false);
}

#[tokio::test]
async fn what_was_said_in_a_worktree_stays_with_the_project_after_its_removal() {
    let bench = Bench::new();
    let [alpha, beta] = ["project_alpha", "project_beta"].map(|name| bench.folder(name));
    let own = alpha.join(".git/worktrees/side");
    std::fs::create_dir_all(&own).unwrap();
    let side = bench.dir.path().join("side");
    std::fs::create_dir(&side).unwrap();
    std::fs::write(own.join("commondir"), "../..\n").unwrap();
    std::fs::write(side.join(".git"), format!("gitdir: {}\n", own.display())).unwrap();
    let side = side.canonicalize().unwrap();
    bench.talk(&side, "first", &[HABIT, FACT]).await;
    std::fs::remove_dir_all(&side).unwrap();
    std::fs::remove_dir_all(&own).unwrap();
    check(&bench.recalled(&alpha).await, true, true);
    bench.learn(&beta).await;
    check(&bench.recalled(&alpha).await, true, true);
    check(&bench.recalled(&beta).await, true, false);
    // Another project in the same place does not take it over.
    std::fs::create_dir_all(side.join(".git")).unwrap();
    check(&bench.recalled(&side).await, true, false);
    // A folder that becomes a repository later keeps what was said in it.
    let own = "The ferry ledger opens with the word lilac.";
    bench.talk(&beta, "second", &[own]).await;
    std::fs::create_dir_all(beta.join(".git")).unwrap();
    let engine = bench.recalled(&beta).await;
    assert!(engine.contains("lilac"), "{engine}");
}

#[tokio::test]
async fn a_saved_fact_keeps_its_scope_and_a_correction_inherits_it() {
    let bench = Bench::new();
    let [alpha, beta] = ["project_alpha", "project_beta"].map(|name| bench.folder(name));
    let lines = bench.talk(&alpha, "first", &[HABIT, FACT]).await;
    let seat = bench.seat();
    seat.start("moirai").await.unwrap();
    for line in &lines {
        seat.register_source(&line.source).await.unwrap();
    }
    let tool = || Remember::new(seat.clone());
    tool()
        .in_layer(Layer::Personal)
        .keep(&bench.owner, &lines[0], HABIT, At(1))
        .await
        .unwrap();
    tool()
        .keep(&bench.owner, &lines[1], FACT, At(1))
        .await
        .unwrap();
    check(&bench.recalled(&beta).await, true, false);
    check(&bench.recalled(&alpha).await, true, true);

    let update = "I prefer commit messages in the past tense.";
    let correction = bench.talk(&beta, "second", &[update]).await.remove(0);
    seat.register_source(&correction.source).await.unwrap();
    let rows = seat.read("moirai", &bench.owner, 0, 1).await.unwrap();
    let body: Value = serde_json::from_str(&rows[0].proposal.body.0).unwrap();
    let old = psys_cognition::moirai::FactPlace::from_fact(rows[0].seq, &body["facts"][0]).unwrap();
    // Repeating the same correction is accepted, as after a lost reply.
    for _ in 0..2 {
        tool()
            .replace(&bench.owner, old.clone(), &correction, update, At(2))
            .await
            .unwrap();
    }
    let here = bench.recalled(&alpha).await;
    check(&here, false, true);
    assert!(here.contains(update), "{here}");
}

#[tokio::test]
async fn a_line_names_the_session_it_was_first_said_in() {
    let bench = Bench::new();
    let alpha = bench.folder("project_alpha");
    let name = r#"odd/"name"}/7"#;
    let line = bench.talk(&alpha, name, &[FACT]).await.remove(0);
    let folders = Folders::new(&bench.db);
    let of = |id: &str| folders.folder(&bench.owner, id);
    assert_eq!(of(&line.source.id), workspace(alpha.to_str().unwrap()));
    let stranger = Owner::new("psyche", "someone", "core").unwrap();
    assert_eq!(folders.folder(&stranger, &line.source.id), None);
    for id in ["line", "line/{}/1/0", "record:1", "line/not json"] {
        assert_eq!(of(id), None, "{id}");
    }
}
