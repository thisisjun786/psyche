// SPDX-License-Identifier: AGPL-3.0-only
//! The real binary with PostgreSQL: a conversation is collected beside the
//! ledger, and one that cannot be collected goes on as if nothing happened.
#[path = "support/database.rs"]
mod database;
#[allow(dead_code)]
mod support;

use database::{connect, database, number};
use psys_mock_gateway::{MockGateway, Reply, Request};
use serde_json::json;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
    time::{Duration, Instant},
};

const CORE: &str = "core:
  engines: {required: [lachesis]}
  behavior: [mood_and_closeness]
";

fn gateway() -> MockGateway {
    MockGateway::answering(|request: &Request| {
        let chat = request.body["text"]["format"]["name"].is_null();
        let text = if chat { "DONE" } else { "{}" };
        let event = json!({"type":"response.completed","response":{"model":"fixture-7","output":[
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}]}});
        Reply::Raw(format!("data: {event}\n\n"))
    })
}

fn product(home: &Path, more: &str) {
    let folder = home.join("product");
    fs::create_dir_all(folder.join("agents")).unwrap();
    let version = env!("CARGO_PKG_VERSION");
    let head = format!("format: unstable-1\nname: harbor\nmade_for: {version}\n");
    fs::write(folder.join("product.yaml"), format!("{head}{CORE}{more}")).unwrap();
    let agent = "name: Mara\npersonality: Trusts tide tables\n";
    fs::write(folder.join("agents/mara.yaml"), agent).unwrap();
    fs::create_dir_all(home.join("work")).unwrap();
}

fn psyche(home: &Path, gateway: &MockGateway, url: &str) -> Command {
    let mut command = support::binary();
    command
        .current_dir(home.join("work"))
        .env("PSYCHE_HOME", home)
        .env("PSYCHE_PRODUCT", home.join("product"))
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "local")
        .env("PSYCHE_SEAT_POSTGRES", url);
    command
}

fn talk(mut command: Command, words: &str) -> Output {
    command.args(["run", "--model", "fixture", "--wait-engines"]);
    command.args(["--session", "talk", words]).output().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PostgreSQL"]
async fn a_conversation_is_collected_once_and_can_be_rated() {
    database("talk", |url| async move {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        product(home, "feedback: {explicit: true}\n");
        let gateway = gateway();
        let first = talk(psyche(home, &gateway, &url), "Please call me Captain.");
        assert!(first.status.success(), "{first:?}");
        let db = connect(&url).await;
        let steps = "SELECT count(*) FROM psyche_corpus.steps WHERE stream LIKE 'session/%'";
        let after_one = number(&db, steps).await;
        // The conversation itself is in PostgreSQL and in no file, and every one of
        // its answers arrived.
        let answers = "SELECT count(*) FROM psyche_session.lines WHERE body LIKE '%DONE%'";
        assert!(number(&db, answers).await >= 1);
        let owners = fs::read_dir(home.join("sessions")).unwrap();
        // "talk" in hex, which is what its file would be called.
        let file =
            |entry: std::io::Result<fs::DirEntry>| entry.unwrap().path().join("s74616c6b.jsonl");
        assert!(owners.map(file).all(|file| !file.exists()));
        let collected = "SELECT count(*) FROM psyche_corpus.steps
            WHERE stream LIKE 'session/%' AND kind='answer'";
        assert_eq!(number(&db, collected).await, 1);
        let row = db
            .query_one(
                "SELECT s.route, s.model, e.origin, e.root = e.id
                 FROM psyche_corpus.steps s JOIN psyche_corpus.episodes e ON e.id=s.episode
                 WHERE s.kind='model' AND s.module='icarus'",
                &[],
            )
            .await
            .unwrap();
        let (route, model): (&str, &str) = (row.get(0), row.get(1));
        assert_eq!((route, model), ("gateway", "fixture-7"));
        assert_eq!(row.get::<_, &str>(2), "person");
        assert!(row.get::<_, bool>(3));
        // What the engine decided is there as well, and no words of anybody.
        let decided = "SELECT count(*) FROM psyche_corpus.steps WHERE module='lachesis'";
        assert!(number(&db, decided).await > 0);
        let words = "SELECT count(*) FROM psyche_corpus.steps WHERE body::text LIKE '%Captain%'";
        assert_eq!(number(&db, words).await, 0);
        // The journal was read to its last line, and nothing came after that.
        let finished = fs::read(home.join("sessions/corpus.finished")).unwrap();
        let finished: serde_json::Value = serde_json::from_slice(&finished).unwrap();
        let (_, last) = finished.as_object().unwrap().iter().next().unwrap();
        let end = "SELECT max(position) FROM psyche_corpus.steps WHERE stream LIKE 'session/%'";
        assert_eq!(last[1], number(&db, end).await);
        // The next turn adds its own steps and repeats none.
        let second = talk(psyche(home, &gateway, &url), "And now?");
        assert!(second.status.success(), "{second:?}");
        assert!(number(&db, steps).await > after_one);
        let twice = "SELECT count(*) FROM psyche_corpus.steps WHERE kind='words'";
        assert_eq!(number(&db, twice).await, 2);

        let rate = |words: &[&str]| {
            let mut command = psyche(home, &gateway, &url);
            command.arg("feedback").args(words).output().unwrap()
        };
        for words in [&["good"][..], &["bad", "too", "short"]] {
            let rated = rate(words);
            assert!(rated.status.success(), "{rated:?}");
        }
        let last = db
            .query_one(
                "SELECT g.good, g.reason, s.kind FROM psyche_corpus.signals g
                 JOIN psyche_corpus.steps s ON s.id=g.step
                 WHERE g.kind='feedback' ORDER BY g.revision DESC LIMIT 1",
                &[],
            )
            .await
            .unwrap();
        assert!(!last.get::<_, bool>(0));
        assert_eq!(last.get::<_, &str>(1), "too short");
        assert_eq!(last.get::<_, &str>(2), "answer");
        let mut doctor = psyche(home, &gateway, &url);
        let doctor = doctor.arg("doctor").output().unwrap();
        let text = String::from_utf8(doctor.stdout).unwrap();
        assert!(!text.contains("collection"), "{text}");
        // Everything of an old conversation is there, so it is not behind, also
        // when the note of finished journals is gone.
        fs::remove_file(home.join("sessions/corpus.finished")).unwrap();
        let age = "UPDATE psyche_session.lines
            SET body=regexp_replace(body,'\"at\":\\d+','\"at\":1000')";
        db.batch_execute(age).await.unwrap();
        let mut doctor = psyche(home, &gateway, &url);
        let doctor = doctor.arg("doctor").output().unwrap();
        let text = String::from_utf8(doctor.stdout).unwrap();
        assert!(!text.contains("collection"), "{text}");
        // A conversation that was never collected is no secret of the store.
        db.batch_execute("TRUNCATE psyche_corpus.steps, psyche_corpus.refs, psyche_corpus.signals")
            .await
            .unwrap();
        let mut doctor = psyche(home, &gateway, &url);
        let doctor = doctor.arg("doctor").output().unwrap();
        let text = String::from_utf8(doctor.stdout).unwrap();
        assert!(text.contains("behind the conversations"), "{text}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PostgreSQL"]
async fn the_owner_takes_out_files_and_deletes_what_was_collected() {
    database("files", |url| async move {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        product(home, "");
        let gateway = gateway();
        for words in ["Please call me Captain.", "My locker number is 4417."] {
            let output = talk(psyche(home, &gateway, &url), words);
            assert!(output.status.success(), "{output:?}");
        }
        let corpus = |words: &[&str]| {
            let mut command = psyche(home, &gateway, &url);
            // Turning the collection off keeps nobody from what it has.
            command.env("PSYCHE_CORPUS", "off").arg("corpus");
            let output = command.args(words).output().unwrap();
            let text = String::from_utf8_lossy(&output.stdout).into_owned();
            (output.status.success(), text, output)
        };
        let out = home.join("out");
        let read = |folder: &Path, format: &str| -> String {
            let split = ["train", "holdout"].map(|split| {
                fs::read_to_string(folder.join(format!("{split}.{format}.jsonl"))).unwrap()
            });
            split.concat()
        };
        for format in ["sft", "atif", "dpo", "reranker"] {
            let (done, said, output) = corpus(&["export", format, out.to_str().unwrap()]);
            assert!(done, "{output:?}");
            assert!(said.contains("version 1 has"), "{said}");
            // Both requests were made again from the journal and had the front
            // that their receipts tell.
            if format != "reranker" {
                assert!(said.contains("2 requests are the ones"), "{said}");
                assert!(!said.contains(" front"), "{said}");
            }
        }
        let sft = read(&out, "sft");
        assert!(
            sft.contains("Please call me Captain.") && sft.contains("DONE"),
            "{sft}"
        );
        assert!(sft.contains("Trusts tide tables"), "{sft}");
        assert!(read(&out, "atif").contains("ATIF-v2.0"));
        // Files are never written over.
        let (done, ..) = corpus(&["export", "sft", out.to_str().unwrap()]);
        assert!(!done);
        let db = connect(&url).await;
        let noted = "SELECT count(*) FROM psyche_corpus.datasets";
        assert_eq!(number(&db, noted).await, 4);

        // A connection that is not wanted leaves nothing of its turns.
        let other = home.join("other");
        let (done, said, _) = corpus(&[
            "export",
            "sft",
            other.to_str().unwrap(),
            "--route",
            "elsewhere",
        ]);
        assert!(done && said.contains(" route"), "{said}");
        assert_eq!(read(&other, "sft"), "");

        // What the person deletes in the conversation is in no later file.
        assert!(sft.contains("4417"));
        let gone = talk(
            psyche(home, &gateway, &url),
            "Forget what I told you about my locker number",
        );
        assert!(gone.status.success(), "{gone:?}");
        let after = home.join("after");
        let (done, said, _) = corpus(&["export", "atif", after.to_str().unwrap()]);
        assert!(done && said.contains(" gone"), "{said}");
        let rest = read(&after, "atif");
        assert!(rest.contains("Captain") && !rest.contains("4417"), "{rest}");

        // No model is here to order anything again, and nobody is asked instead.
        let asked = gateway.requests().len();
        let (done, _, output) = corpus(&["replay"]);
        assert!(!done);
        let why = String::from_utf8_lossy(&output.stderr);
        assert!(why.contains("psyche models fetch"), "{why}");
        assert_eq!(gateway.requests().len(), asked);

        let steps = "SELECT count(*) FROM psyche_corpus.steps WHERE stream LIKE 'session/%'";
        let lines = "SELECT count(*) FROM psyche_session.lines";
        let kept = number(&db, lines).await;
        assert!(number(&db, steps).await > 0);
        let (done, said, _) = corpus(&["forget", "talk"]);
        assert!(done && said.starts_with("Deleted 1 episodes"), "{said}");
        assert_eq!(number(&db, steps).await, 0);
        assert_eq!(number(&db, lines).await, kept);
        let (done, ..) = corpus(&["forget"]);
        assert!(!done);
        let (done, ..) = corpus(&["forget", "--all"]);
        assert!(done);
        let mine = "SELECT count(*) FROM psyche_corpus.episodes e
            JOIN psyche_corpus.scopes s ON s.id=e.scope WHERE s.agent='mara'";
        assert_eq!(number(&db, mine).await, 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PostgreSQL"]
async fn a_collection_that_hangs_or_is_broken_changes_no_answer() {
    database("broken", |url| async move {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        // This product says nothing about feedback, and runs like any other.
        product(home, "");
        let gateway = gateway();
        let started = Instant::now();
        let good = talk(psyche(home, &gateway, &url), "Hello.");
        let usual = started.elapsed();
        assert!(good.status.success(), "{good:?}");
        let mut db = connect(&url).await;
        let held = db.transaction().await.unwrap();
        held.batch_execute("LOCK TABLE psyche_corpus.steps IN ACCESS EXCLUSIVE MODE")
            .await
            .unwrap();
        let started = Instant::now();
        let hung = talk(psyche(home, &gateway, &url), "Hello again.");
        let waited = started.elapsed();
        assert!(hung.status.success(), "{hung:?}");
        assert_eq!(hung.stdout, good.stdout);
        // A short time at the end, three times at most, and nothing for each step.
        assert!(
            waited < usual + Duration::from_secs(8),
            "{waited:?} {usual:?}"
        );
        held.rollback().await.unwrap();
        // A later version of the tables refuses this one.
        db.batch_execute("INSERT INTO psyche_corpus.migrations VALUES (99)")
            .await
            .unwrap();
        let broken = talk(psyche(home, &gateway, &url), "Still there?");
        assert!(broken.status.success(), "{broken:?}");
        assert_eq!(broken.stdout, good.stdout);
        let said = String::from_utf8(broken.stderr).unwrap();
        assert_eq!(said.matches("collection for training").count(), 1, "{said}");
        // What was missed comes in once the store is well again.
        db.batch_execute("DELETE FROM psyche_corpus.migrations WHERE version=99")
            .await
            .unwrap();
        let healed = talk(psyche(home, &gateway, &url), "Good.");
        assert!(healed.status.success(), "{healed:?}");
        let words = "SELECT count(*) FROM psyche_corpus.steps WHERE kind='words'";
        assert_eq!(number(&db, words).await, 4);
        // It asks for no rating, and takes none.
        let mut rate = psyche(home, &gateway, &url);
        let rated = rate.args(["feedback", "good"]).output().unwrap();
        assert!(!rated.status.success());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PostgreSQL"]
async fn the_owner_can_turn_the_collection_off_and_it_asks_no_model() {
    database("off", |url| async move {
        let gateway = gateway();
        let run = |setting: &str| {
            let dir = tempfile::tempdir().unwrap();
            product(dir.path(), "");
            let mut command = psyche(dir.path(), &gateway, &url);
            command.env("PSYCHE_CORPUS", setting);
            let before = gateway.requests().len();
            let output = talk(command, "Hello.");
            assert!(output.status.success(), "{output:?}");
            gateway.requests().len() - before
        };
        run("off");
        let db = connect(&url).await;
        let schema = "SELECT count(*) FROM pg_namespace WHERE nspname='psyche_corpus'";
        assert_eq!(number(&db, schema).await, 0);
        // A busy computer can cut an engine short, which asks less in that run.
        assert!((0..3).any(|_| run("on") == run("off")));
        assert_eq!(number(&db, schema).await, 1);
    })
    .await;
}
