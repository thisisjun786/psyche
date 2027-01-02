// SPDX-License-Identifier: AGPL-3.0-only
//! Recall by meaning, end to end. Settings come from the environment, so a
//! host with scripted models runs in a child process.
#[path = "support/database.rs"]
mod database;
#[allow(dead_code)]
mod support;

use psys::{cli, corpus::command::replay, live::App, models::RecallModels, program};
use psys_cognition::mind::ports::{Embed, Judge, PortError, Use};
use psys_corpus::export::{Found, Originals};
use psys_corpus_pg::{Archive, PgCorpus};
use psys_embed::{DEFAULT_EMBED, DEFAULT_JUDGE};
use psys_outlets::{BoxFuture, Cancel, Ranked, Rerank, corpus::Original, outlets::SourceRef};
use serde_json::{Value, json};
use std::{
    path::Path,
    process::{Command, Output, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use support::Gateway;

const QUESTION: &str = "Any tips to keep the kitchen clean?";
const MEMORY: &str = "We installed a granite countertop near the sink.";
const DISTRACTOR: &str = "Yesterday Omar polished some hallway mirrors.";
const UNRELATED: &str = "The train to Leeds leaves at noon.";
const NOTICE: &str = "psyche models fetch";

/// Characters for one recalled line with its date and framing.
const ONE_ENTRY: &str = "260";

/// Places the distractor nearest the question and the memory just behind it.
struct Scripted;

/// Stored lines take far longer than a session may stay open for them.
struct Slow;

impl Embed for Slow {
    fn name(&self) -> &str {
        "slow"
    }
    fn dims(&self) -> usize {
        2
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        Box::pin(async move {
            if purpose == Use::Stored {
                eprintln!("SLOW BATCH");
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            Scripted.embed(texts, purpose, cancel).await
        })
    }
}

impl Embed for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn dims(&self) -> usize {
        2
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        let rows = texts.iter().map(|text| {
            if purpose == Use::Stored && text == MEMORY {
                eprintln!("STORED VECTOR");
            }
            match text.as_str() {
                QUESTION => vec![1.0, 0.0],
                DISTRACTOR => vec![0.96, 0.28],
                MEMORY => vec![0.8, 0.6],
                _ => vec![-1.0, 0.0],
            }
        });
        let rows = rows.collect();
        Box::pin(async { Ok(rows) })
    }
}

impl Judge for Scripted {
    fn name(&self) -> Option<&str> {
        Some("scripted-judge")
    }
    fn score<'a>(
        &'a self,
        question: &'a str,
        texts: &'a [String],
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
        assert_eq!(question, QUESTION);
        let rows = texts.iter().map(|t| f32::from(t.contains(MEMORY)));
        let rows = rows.collect();
        Box::pin(async { Ok(rows) })
    }
}

#[test]
fn scripted_host() {
    let Ok(models) = std::env::var("PSYCHE_TEST_MODELS") else {
        return;
    };
    let app = App::default();
    let embed: Option<Arc<dyn Embed>> = match models.as_str() {
        "none" => None,
        "slow" => Some(Arc::new(Slow)),
        _ => Some(Arc::new(Scripted)),
    };
    let app = app.with_recall_models(RecallModels {
        embed,
        shadow: None,
        judge: models.contains("judge").then(|| Arc::new(Scripted) as _),
    });
    let exit = program::execute(
        &app,
        cli::parse(arguments("today", "moirai", QUESTION)).unwrap(),
        &std::env::current_dir().unwrap(),
        std::io::empty(),
        &mut std::io::stderr(),
        &mut std::io::stderr(),
    );
    assert!(matches!(exit, Ok(cli::Exit::Success)));
}

fn arguments(session: &str, engines: &str, text: &str) -> Vec<String> {
    let line = [
        "run",
        "--model",
        "fixture",
        "--session",
        session,
        "--engines",
        engines,
        text,
    ];
    line.map(String::from).into()
}

fn done() -> String {
    let item = json!({"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":"DONE"}]});
    let event = json!({"type":"response.completed","response":{"output":[item]}});
    format!("data: {event}\n\n")
}

/// The folder and the address of its PostgreSQL, if it has one.
struct Home(tempfile::TempDir, Option<String>);

impl Home {
    /// Three earlier conversations, one line each.
    fn new() -> Self {
        Self::over(None)
    }

    fn over(address: Option<String>) -> Self {
        let home = Self(
            tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap(),
            address,
        );
        std::fs::create_dir(home.path().join("work")).unwrap();
        for (i, text) in [MEMORY, DISTRACTOR, UNRELATED].into_iter().enumerate() {
            let mut command = support::binary();
            command.args(arguments(&format!("day-{i}"), "none", text));
            home.finish(&mut command);
        }
        home
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    /// Returns what the chat model received and the messages on stderr.
    fn finish(&self, command: &mut Command) -> (String, String) {
        // The background worker may also ask. It gets no usable answer.
        let gateway = Gateway::routed(1000, |_| Some(done()));
        let output = command
            .envs(self.1.iter().map(|_| ("PSYCHE_SEAT_STORAGE", "")))
            .envs(self.1.iter().map(|url| ("PSYCHE_SEAT_POSTGRES", url)))
            .current_dir(self.path().join("work"))
            .env("PSYCHE_HOME", self.path())
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "local")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let log = errors(&output);
        assert!(output.status.success(), "{log}");
        let requests = gateway.requests();
        let chat = |r: &&Value| r["text"]["format"].is_null();
        let chat = requests.iter().find(chat).unwrap();
        (chat["input"].to_string(), log)
    }

    /// Ask in a new conversation, through a host with the named models.
    fn ask(self, models: &str) -> (String, String) {
        self.ask_within(models, "32000")
    }

    /// The same with this many characters for recalled memories.
    fn ask_within(self, models: &str, chars: &str) -> (String, String) {
        let built = support::binary().get_program().to_owned();
        let bin = self.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        // An installed product has its worker beside it.
        let host = bin.join("host");
        std::fs::hard_link(std::env::current_exe().unwrap(), &host).unwrap();
        let worker = Path::new(&built).with_file_name("psyche-worker");
        std::fs::hard_link(worker, bin.join("psyche-worker")).unwrap();
        let mut command = Command::new(host);
        command
            .env_clear()
            .env("PSYCHE_POSTGRES_PROGRAMS", "")
            .args(["--exact", "scripted_host", "--nocapture"])
            .env("PSYCHE_RECALL_CHARS", chars)
            .env("PSYCHE_TEST_MODELS", models);
        self.finish(&mut command)
    }

    /// Ask in a new conversation, through the shipped command.
    fn ask_shipped(self, settings: &[(&str, &str)], question: &str) -> (String, String) {
        let mut command = support::binary();
        command
            .envs(settings.iter().copied())
            .args(arguments("today", "moirai", question));
        self.finish(&mut command)
    }
}

fn errors(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn vectors_find_and_the_judge_orders_what_shared_words_miss() {
    let (sent, log) = Home::new().ask("none");
    assert!(!sent.contains(MEMORY), "{sent}");
    assert!(!log.contains("STORED VECTOR"));

    let (sent, log) = Home::new().ask("embed");
    assert!(log.contains("STORED VECTOR"), "{log}");
    // With room for both, the note follows the order of the conversations.
    let place = |text| sent.find(text).unwrap_or_else(|| panic!("{text}: {sent}"));
    assert!(place(MEMORY) < place(DISTRACTOR), "{sent}");

    // With room for one, the better match is the one that is sent.
    let (sent, _) = Home::new().ask_within("embed", ONE_ENTRY);
    assert!(
        sent.contains(DISTRACTOR) && !sent.contains(MEMORY),
        "{sent}"
    );
    let (sent, _) = Home::new().ask_within("embed,judge", ONE_ENTRY);
    assert!(
        sent.contains(MEMORY) && !sent.contains(DISTRACTOR),
        "{sent}"
    );
}

/// A reranking model of this computer that likes short memories.
struct Short;

impl Rerank for Short {
    fn name(&self) -> &str {
        "short"
    }
    fn cap(&self) -> usize {
        32
    }
    fn reads(&self, _: &str, _: &[String]) -> bool {
        true
    }
    fn rerank<'a>(
        &'a self,
        _: &'a str,
        documents: &'a [String],
        _: Option<usize>,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Ranked>, PortError>> {
        let places = documents.iter().enumerate();
        let ranked = places.map(|(index, text)| Ranked {
            index,
            score: -(text.len() as f32),
        });
        let ranked = ranked.collect();
        Box::pin(async { Ok(ranked) })
    }
}

/// Every address still has something. A ranking needs only the words of its question.
struct Standing;

impl Originals for Standing {
    fn find<'a>(&'a self, _: Original, source: &'a SourceRef) -> BoxFuture<'a, Found> {
        let found = match source.id.contains("/asked/") {
            true => Found::Text(QUESTION.into()),
            false => Found::Here,
        };
        Box::pin(async { found })
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PostgreSQL"]
async fn what_recall_asks_its_models_is_collected_and_can_be_run_again() {
    database::database("recall", |url| async move {
        let address = url.clone();
        let asked = move || Home::over(Some(address)).ask("embed,judge");
        let (sent, log) = tokio::task::spawn_blocking(asked).await.unwrap();
        assert!(sent.contains(MEMORY), "{sent} {log}");
        let db = database::connect(&url).await;
        let embedded = "SELECT count(*) FROM psyche_corpus.steps WHERE kind='embedding'
            AND module='rhea' AND model='scripted' AND outcome='done' AND body->>'purpose'=";
        for purpose in ["'stored'", "'asked'"] {
            let sql = format!("{embedded}{purpose}");
            assert!(database::number(&db, &sql).await > 0, "{purpose}");
        }
        let row = db
            .query_one(
                "SELECT s.route, s.model, s.body, e.kind, e.id,
                    (SELECT r.store||' '||r.address FROM psyche_corpus.refs r
                     WHERE r.step=s.id AND r.role='query'),
                    (SELECT count(*) FROM psyche_corpus.refs r
                     WHERE r.step=s.id AND r.role='candidate'),
                    (SELECT count(*) FROM psyche_corpus.refs r
                     WHERE r.step=s.id AND r.role='made_from' AND r.store='session')
                 FROM psyche_corpus.steps s JOIN psyche_corpus.episodes e ON e.id=s.episode
                 WHERE s.kind='ranking' AND s.module='rhea' LIMIT 1",
                &[],
            )
            .await
            .unwrap();
        // The host handed the model over and did not say how it is reached.
        let (route, model): (&str, &str) = (row.get(0), row.get(1));
        assert_eq!((route, model), ("unrecorded", "scripted-judge"));
        let body: Value = row.get(2);
        let candidates: i64 = row.get(6);
        let scores = body["scores"].as_array().unwrap();
        assert_eq!(i64::try_from(scores.len()).unwrap(), candidates);
        assert!(scores.contains(&json!(1.0)) && scores.contains(&json!(0.0)));
        assert_eq!(row.get::<_, &str>(3), "conversation");
        // The question is named, and the collection has no copy of it.
        let named = psys_corpus::hex(&psys_corpus::sha256(QUESTION.as_bytes()));
        let query = row.get::<_, &str>(5);
        assert!(
            query.starts_with("session ") && query.ends_with(&format!("/{named}")),
            "{query}"
        );
        let copies = "SELECT count(*) FROM psyche_corpus.blobs WHERE sha256=sha256($1)";
        let copies = db.query_one(copies, &[&QUESTION.as_bytes()]).await.unwrap();
        assert_eq!(copies.get::<_, i64>(0), 0);
        assert!(row.get::<_, i64>(7) > 0);
        let first: String = row.get(4);

        let ledger = "SELECT coalesce(sum(pg_total_relation_size(c.oid)), 0)::bigint
            FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
            WHERE n.nspname='psyche_seat' AND c.relkind='r'";
        let before = database::number(&db, ledger).await;
        let (config, _) = psys_ledger_pg::local_config(&url).unwrap();
        let mut archive = Archive::open(&config).await.unwrap();
        let store = PgCorpus::new(config);
        let pilot = ("pilot", 3);
        let done = replay(&mut archive, &store, &Standing, pilot, &Short).await;
        let done = done.ok().unwrap();
        assert!(done.episodes == 1 && done.rankings > 0, "{done:?}");
        assert_eq!(database::number(&db, ledger).await, before);
        let row = db
            .query_one(
                "SELECT DISTINCT e.replay_of, e.generation, e.origin, s.route, s.model
                 FROM psyche_corpus.episodes e JOIN psyche_corpus.steps s ON s.episode=e.id
                 WHERE e.replay_of IS NOT NULL",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(row.get::<_, String>(0), first);
        assert_eq!(row.get::<_, i32>(1), 1);
        let said: [&str; 3] = [row.get(2), row.get(3), row.get(4)];
        assert_eq!(said, ["replay", "local", "short"]);
    })
    .await;
}

#[test]
fn a_run_ends_while_the_background_worker_is_still_embedding() {
    let home = Home::new();
    let start = Instant::now();
    let (_, log) = home.ask("slow");
    assert!(log.contains("still indexing"), "{log}");
    // Opening gave up on the first batch. The worker normally begins another.
    assert!(log.contains("SLOW BATCH"), "{log}");
    assert!(start.elapsed() < Duration::from_secs(40), "{log}");
}

#[test]
fn an_empty_cache_keeps_word_search_and_says_how_to_fetch() {
    let question = "Which countertop did we install?";
    let (sent, log) = Home::new().ask_shipped(&[], question);
    assert!(sent.contains(MEMORY), "{sent}");
    assert_eq!(log.matches(NOTICE).count(), 1, "{log}");

    let off = [("PSYCHE_EMBED_MODEL", "off"), ("PSYCHE_JUDGE_MODEL", "off")];
    let (sent, log) = Home::new().ask_shipped(&off, question);
    assert!(sent.contains(MEMORY), "{sent}");
    assert!(!log.contains(NOTICE), "{log}");
}

#[test]
fn fetch_checks_its_settings_before_any_download() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("models");
    for (args, name, value, code) in [
        (&["models"][..], "HOME", "/missing", 2),
        (&["models", "fetch", "extra"], "HOME", "/missing", 2),
        (&["models", "fetch"], "PSYCHE_JUDGE_MODEL", "other", 3),
        (&["models", "fetch"], "PSYCHE_EMBED_MODEL", "other", 3),
        (&["models", "fetch"], "PSYCHE_EMBED_MODEL", DEFAULT_JUDGE, 3),
        (&["models", "fetch"], "PSYCHE_JUDGE_MODEL", DEFAULT_EMBED, 3),
    ] {
        let mut command = support::binary();
        if name != "HOME" {
            command.env("PSYCHE_EMBED_CACHE", &cache);
        }
        let output = command.args(args).env(name, value).output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{}", errors(&output));
        assert!(output.stdout.is_empty());
        assert!(!cache.exists());
    }
}

#[test]
#[ignore = "requires explicitly fetched defaults in PSYCHE_EMBED_CACHE"]
fn shipped_models_find_a_memory_that_shares_no_words() {
    let cache = std::env::var("PSYCHE_EMBED_CACHE").unwrap();
    let cached = [("PSYCHE_EMBED_CACHE", cache.as_str())];
    // Verified files are kept, so this needs no connection.
    let fetch = support::binary()
        .args(["models", "fetch"])
        .envs(cached)
        .output()
        .unwrap();
    assert!(fetch.status.success(), "{}", errors(&fetch));
    assert_eq!(String::from_utf8_lossy(&fetch.stdout).lines().count(), 2);

    let (sent, log) = Home::new().ask_shipped(&cached, QUESTION);
    assert!(!log.contains(NOTICE), "{log}");
    let place = |text| sent.find(text);
    let memory = place(MEMORY).unwrap_or_else(|| panic!("{sent}"));
    assert!(
        place(UNRELATED).is_none_or(|other| memory < other),
        "{sent}"
    );
}
