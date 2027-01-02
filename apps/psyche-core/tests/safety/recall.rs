// SPDX-License-Identifier: AGPL-3.0-only
//! The recall index beside the PostgreSQL seat, end to end. Settings come from
//! the environment, so a host with a scripted model runs in a child process.
use crate::{
    conversation::{answer, response},
    postgres::{self, Database},
    support::{Gateway, binary},
};
use psys::{cli, live::App, models::RecallModels, program};
use psys_cognition::mind::ports::{Embed, PortError, Use};
use psys_mock_gateway::{MockGateway, Reply};
use psys_outlets::{BoxFuture, Cancel};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};
use tokio_postgres::types::ToSql;

const QUESTION: &str = "Any tips to keep the kitchen clean?";
const MEMORY: &str = "We installed a granite countertop near the sink.";
const OTHER: &str = "Yesterday Omar polished some hallway mirrors.";
/// Where the shipped local models are, if this run has them.
const CACHE: &str = "PSYCHE_EMBED_CACHE";
const NOTICE: &str = "builds its own in memory";

/// A model name and its vector size.
struct Scripted(&'static str, usize);

impl Embed for Scripted {
    fn name(&self) -> &str {
        self.0
    }
    fn dims(&self) -> usize {
        self.1
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        let rows = texts.iter().map(|text| {
            if purpose == Use::Stored && [MEMORY, OTHER].contains(&text.as_str()) {
                eprintln!("STORED {text}");
            }
            let mut row = vec![0.0; self.1];
            (row[0], row[1]) = match text.as_str() {
                QUESTION => (1.0, 0.0),
                MEMORY => (0.96, 0.28),
                OTHER => (0.8, 0.6),
                _ => (-1.0, 0.0),
            };
            row
        });
        let rows = rows.collect();
        Box::pin(async { Ok(rows) })
    }
}

/// The model "remote" while its service is away.
struct Down;

impl Embed for Down {
    fn name(&self) -> &str {
        "remote"
    }
    fn dims(&self) -> usize {
        3
    }
    fn embed<'a>(
        &'a self,
        _: &'a [String],
        _: Use,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        Box::pin(async { Err(PortError("away".into())) })
    }
}

#[test]
fn scripted_host() {
    let Ok(model) = std::env::var("PSYCHE_TEST_MODEL") else {
        return;
    };
    let embed: Option<Arc<dyn Embed>> = match model.as_str() {
        "remote" => Some(Arc::new(Scripted("remote", 3))),
        "outage" => Some(Arc::new(Down)),
        "local" => Some(Arc::new(Scripted("local", 384))),
        "first" => Some(Arc::new(Scripted("first", 2))),
        "second" => Some(Arc::new(Scripted("second", 2))),
        "wide" => Some(Arc::new(Scripted("wide", 3))),
        _ => None,
    };
    let args = std::env::var("PSYCHE_TEST_SESSION").unwrap();
    let exit = program::execute(
        &App::default().with_recall_models(RecallModels {
            embed,
            shadow: matches!(model.as_str(), "remote" | "outage")
                .then(|| Arc::new(Scripted("local", 384)) as _),
            judge: None,
        }),
        cli::parse(arguments("run", &args, "moirai", &[QUESTION])).unwrap(),
        &std::env::current_dir().unwrap(),
        std::io::empty(),
        &mut std::io::stderr(),
        &mut std::io::stderr(),
    );
    assert!(matches!(exit, Ok(cli::Exit::Success)));
}

fn arguments(mode: &str, session: &str, engines: &str, rest: &[&str]) -> Vec<String> {
    let fixed = [
        mode,
        "--model",
        "fixture",
        "--session",
        session,
        "--engines",
        engines,
    ];
    fixed.iter().chain(rest).map(|s| (*s).to_owned()).collect()
}

struct Home<'a> {
    dir: tempfile::TempDir,
    database: &'a Database,
}

impl<'a> Home<'a> {
    /// One earlier conversation for each line.
    fn new(database: &'a Database, lines: &[&str]) -> Self {
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        fs::create_dir(dir.path().join("work")).unwrap();
        let home = Self { dir, database };
        for (i, line) in lines.iter().enumerate() {
            home.talk(&format!("day-{i}"), line);
        }
        home
    }

    fn command(&self, command: &mut Command, url: String) {
        command
            .current_dir(self.dir.path().join("work"))
            .env("PSYCHE_HOME", self.dir.path())
            .env("PSYCHE_SEAT_STORAGE", "")
            .env("PSYCHE_SEAT_POSTGRES", &self.database.url)
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", url)
            .env("ICARUS_API_KEY", "local");
    }

    fn talk(&self, session: &str, text: &str) -> String {
        self.exchange(session, text, "DONE")
    }

    fn exchange(&self, session: &str, text: &str, reply: &'static str) -> String {
        let gateway = Gateway::routed(1000, |_| Some(answer(reply)));
        let mut command = binary();
        self.command(&mut command, gateway.base_url());
        let args = arguments("run", session, "none", &[text]);
        let output = command.args(args).stdin(Stdio::null()).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// Ask in a new conversation. Returns the chat request and the log.
    fn ask(&self, session: &str, model: &str) -> (String, String) {
        let bin = self.dir.path().join("bin");
        if !bin.exists() {
            // An installed product has its worker beside it.
            fs::create_dir(&bin).unwrap();
            let built = binary().get_program().to_owned();
            let worker = Path::new(&built).with_file_name("psyche-worker");
            fs::hard_link(worker, bin.join("psyche-worker")).unwrap();
            fs::hard_link(std::env::current_exe().unwrap(), bin.join("host")).unwrap();
        }
        // The background worker may also ask. It gets no usable answer.
        let gateway = Gateway::routed(1000, |_| Some(answer("DONE")));
        let mut command = Command::new(bin.join("host"));
        command
            .env_clear()
            .args(["--exact", "recall::scripted_host", "--nocapture"])
            .env("PSYCHE_TEST_MODEL", model)
            .env("PSYCHE_TEST_SESSION", session);
        self.command(&mut command, gateway.base_url());
        let output = command.stdin(Stdio::null()).output().unwrap();
        let log = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{log}");
        let requests = gateway.requests();
        let chat = |r: &&Value| r["text"]["format"].is_null();
        let chat = requests.iter().find(chat).unwrap();
        (chat["input"].to_string(), log)
    }

    /// Ask until the chat holds the memory. A lookup has a short time limit, and
    /// a busy machine can miss it. Every attempt must search the same index.
    fn find(&self, session: &str, model: &str, memory: &str) -> (String, String) {
        let mut logs = String::new();
        for attempt in 0..3 {
            let (sent, log) = self.ask(&format!("{session}-{attempt}"), model);
            logs.push_str(&log);
            if sent.contains(memory) {
                return (sent, logs);
            }
        }
        panic!("{model} never found the memory: {logs}");
    }

    /// Hold a conversation with memory until its engine has read everything. Each
    /// claim is the word that a line must have, and what to keep of that line.
    fn remember(&self, session: &str, claims: &[(&str, &str)]) {
        let claims: Vec<_> = (claims.iter())
            .map(|(word, kept)| ((*word).to_owned(), (*kept).to_owned()))
            .collect();
        let reply = |text: &str| Reply::Raw(answer(text));
        let gateway = MockGateway::answering(move |request| {
            let body = &request.body;
            if body["text"]["format"].is_null() {
                return reply("DONE");
            }
            let input = body["input"].as_array().unwrap().last().unwrap();
            let input = input["content"][0]["text"].as_str().unwrap_or_default();
            let input: Value = serde_json::from_str(input).unwrap_or_default();
            let lines = input["new"].as_array().into_iter().flatten();
            let drawn: Vec<_> = lines
                .filter_map(|line| {
                    let text = line["text"].as_str()?;
                    let (_, kept) = claims.iter().find(|(word, _)| text.contains(word))?;
                    Some(json!({"line":line["line"],"text":kept,
                        "holder":line["speaker"],"kind":"fact"}))
                })
                .collect();
            reply(&json!({"claims":drawn}).to_string())
        });
        let mut command = binary();
        self.command(&mut command, gateway.base_url());
        let args = arguments(
            "run",
            session,
            "moirai",
            &["--wait-engines", "Good morning."],
        );
        let output = command.args(args).stdin(Stdio::null()).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    /// Delete one message from another conversation that does not use memory itself.
    fn delete(&self, session: &str, said_in: &str, seq: i64) {
        let args = json!({"delete":[{"session":said_in,"seq":seq}]});
        let call = response(
            json!({"type":"function_call","id":"fc-1","call_id":"call-1",
            "name":"delete_messages","arguments":args.to_string()}),
        );
        let gateway = Gateway::new(vec![call, answer("Deleted.")]);
        let mut command = binary();
        self.command(&mut command, gateway.base_url());
        let args = arguments("run", session, "none", &["Drop what I said about it."]);
        let output = command.args(args).stdin(Stdio::null()).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let sent = gateway.requests()[1]["input"].to_string();
        assert!(sent.contains("Deleted the text"), "{sent}");
        assert!(!sent.contains("could not follow"), "{sent}");
    }

    /// The request to forget what the person said in a conversation.
    fn forget(&self, session: &str, text: &str) -> String {
        let gateway = Gateway::new(vec![]);
        let mut command = binary();
        self.command(&mut command, gateway.base_url());
        command.env("PSYCHE_ENGINES", "none").args([
            "rpc",
            "--model",
            "fixture",
            "--session",
            session,
        ]);
        crate::support::forget(command, text)
    }

    /// Withdraw through an open session instead of a single command.
    fn forget_live(&self, session: &str, request: &str) -> String {
        let gateway = Gateway::routed(1000, |_| Some(answer("DONE")));
        let mut command = binary();
        self.command(&mut command, gateway.base_url());
        let mut child = command
            .env("PSYCHE_ENGINES", "none")
            .args(["rpc", "--model", "fixture", "--session", session])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let line = json!({"type":"prompt","id":1,"text":request});
        writeln!(child.stdin.take().unwrap(), "{line}").unwrap();
        let output = child.wait_with_output().unwrap();
        String::from_utf8(output.stdout).unwrap()
    }
}

impl Database {
    async fn rows(&self) -> Vec<String> {
        let sql = "SELECT (to_jsonb(d) - 'seq')::text FROM psyche_atropos.docs d ORDER BY 1";
        let rows = self.db.query(sql, &[]).await.unwrap();
        rows.iter().map(|row| row.get(0)).collect()
    }

    /// The tables of Psyche with a row that holds a text, whatever its column.
    async fn holding(&self, text: &str) -> Vec<String> {
        let tables = "SELECT format('%I.%I',schemaname,tablename) FROM pg_tables
            WHERE schemaname LIKE 'psyche%' ORDER BY 1";
        let mut found = Vec::new();
        for table in self.db.query(tables, &[]).await.unwrap() {
            let table: String = table.get(0);
            let sql = format!("SELECT count(*) FROM {table} t WHERE position($1 in t::text)>0");
            let count: i64 = self.db.query_one(&sql, &[&text]).await.unwrap().get(0);
            if count > 0 {
                found.push(table);
            }
        }
        found
    }

    /// The row versions that hold a text. Rebuilding would replace them.
    async fn versions(&self, text: &str) -> Vec<String> {
        self.db
            .query(
                "SELECT owner||' '||xmin::text FROM psyche_atropos.docs
                 WHERE position($1 in body::text)>0 ORDER BY 1",
                &[&text],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect()
    }
}

#[tokio::test]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18 with pgvector"]
async fn a_reopened_folder_searches_the_kept_index_and_forgets_with_it() {
    postgres::databases(|source, _| async move {
        let home = Home::new(&source, &[MEMORY, OTHER]);
        home.exchange("gate", "My gate code is 77120945.", "77120945 it is.");
        // Without a model the index holds words only and has no width yet.
        let (_, log) = home.ask("words", "none");
        assert!(!log.contains(NOTICE), "{log}");
        let words = source.versions(MEMORY).await;
        assert_eq!(words.len(), 1);

        // No word is shared, so only a vector can find the memory.
        let (_, log) = home.find("one", "first", MEMORY);
        assert!(log.contains(&format!("STORED {MEMORY}")), "{log}");
        assert!(!log.contains(NOTICE), "{log}");

        // Another process finds it again without embedding or writing it.
        let kept = source.versions(MEMORY).await;
        assert_eq!(kept.len(), 1);
        let (_, log) = home.find("two", "first", MEMORY);
        assert!(!log.contains("STORED"), "{log}");
        assert_eq!(source.versions(MEMORY).await, kept);

        // A dropped view comes back from the seat and the journals, row by row.
        let rows = source.rows().await;
        assert!(!rows.is_empty());
        let drop = "DROP SCHEMA psyche_atropos CASCADE";
        source.db.batch_execute(drop).await.unwrap();
        let (_, log) = home.find("rebuilt", "first", MEMORY);
        assert!(log.contains(&format!("STORED {MEMORY}")), "{log}");
        let rebuilt = source.rows().await;
        // The questions since then add rows. None of the earlier ones differs.
        for row in &rows {
            assert!(rebuilt.contains(row), "{row}");
        }

        // Both ways to forget erase the words before they report success.
        // Neither session selects memory.
        let receipt = home.talk("day-0", &home.forget("day-0", "granite countertop"));
        assert!(
            receipt.contains("PostgreSQL store confirmed it"),
            "{receipt}"
        );
        assert!(source.versions("granite").await.is_empty());
        assert!(!source.versions(OTHER).await.is_empty());
        // A reply that repeated the words loses them with the message.
        assert_eq!(source.versions("77120945").await.len(), 2);
        home.talk("gate", &home.forget("gate", "gate code"));
        assert!(source.versions("77120945").await.is_empty());
        let receipt = home.forget_live("day-1", &home.forget("day-1", "hallway mirrors"));
        assert!(
            receipt.contains("PostgreSQL store confirmed it"),
            "{receipt}"
        );
        assert!(source.versions("mirrors").await.is_empty());
        let (sent, log) = home.ask("three", "first");
        assert!(
            !sent.contains("granite") && !sent.contains("mirrors"),
            "{sent}"
        );
        assert!(!log.contains("STORED"), "{log}");
        assert!(source.versions("granite").await.is_empty());
    })
    .await;
}

#[tokio::test]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18 with pgvector"]
async fn deleted_messages_leave_no_row_of_any_table_behind() {
    postgres::databases(|source, _| async move {
        let home = Home::new(&source, &[MEMORY, OTHER]);
        // The index and two conversations that recalled the line hold copies.
        home.find("one", "first", MEMORY);
        home.find("two", "first", MEMORY);
        assert!(!source.versions("granite").await.is_empty());
        assert!(!source.holding("granite").await.is_empty());
        let said = "SELECT min(seq) FROM psyche_session.lines WHERE body LIKE '%' || $1 || '%'
            GROUP BY session ORDER BY session LIMIT 1";
        let said = source.db.query_one(said, &[&MEMORY]).await.unwrap();
        home.delete("clean", "day-0", said.get(0));

        assert!(source.versions("granite").await.is_empty());
        assert_eq!(source.holding("granite").await, Vec::<String>::new());
        // Nothing else went with it.
        assert!(!source.versions(OTHER).await.is_empty());
        let (sent, log) = home.ask("three", "first");
        assert!(!sent.contains("granite"), "{sent}");
        assert!(!log.contains("STORED"), "{log}");
        assert_eq!(source.holding("granite").await, Vec::<String>::new());
    })
    .await;
}

#[tokio::test]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18 with pgvector"]
async fn deleted_messages_take_the_memories_drawn_from_them() {
    const SECRET: &str = "marigold-seventeen";
    const KEPT: &str = "blue kettle";
    postgres::databases(|source, _| async move {
        let home = Home::new(
            &source,
            &[
                &format!("My locker phrase is {SECRET}."),
                "I just bought a blue kettle.",
            ],
        );
        home.remember(
            "learns",
            &[
                (
                    SECRET,
                    "The locker of the person opens with marigold-seventeen.",
                ),
                (KEPT, "The person owns a blue kettle."),
            ],
        );
        for table in ["psyche_seat.memories", "psyche_seat.records"] {
            assert!(source.holding(SECRET).await.contains(&table.into()));
            assert!(source.holding(KEPT).await.contains(&table.into()));
        }

        let said = "SELECT min(seq) FROM psyche_session.lines WHERE body LIKE '%' || $1 || '%'
            GROUP BY session ORDER BY session LIMIT 1";
        let said = source.db.query_one(said, &[&SECRET]).await.unwrap();
        home.delete("clean", "day-0", said.get(0));
        assert_eq!(source.holding(SECRET).await, Vec::<String>::new());
        // A step that read the text before can no longer store anything from it.
        let stale = "SELECT count(*) FROM psyche_seat.sources WHERE revision=2
            AND id LIKE 'line/%\"day-0\"%/' || $1 || '/0'";
        let seq = said.get::<_, i64>(0).to_string();
        let stale: i64 = source.db.query_one(stale, &[&seq]).await.unwrap().get(0);
        assert_eq!(stale, 1);
        // What came from another message stays.
        for table in ["psyche_seat.memories", "psyche_seat.records"] {
            assert!(source.holding(KEPT).await.contains(&table.into()));
        }
        // Nor does a later conversation with memory bring it back.
        home.remember("later", &[]);
        assert_eq!(source.holding(SECRET).await, Vec::<String>::new());
    })
    .await;
}

#[tokio::test]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18 with pgvector"]
async fn folders_and_models_in_one_database_stay_apart() {
    postgres::databases(|source, _| async move {
        let home = Home::new(&source, &[MEMORY]);
        // The line in which the person said this, before any note repeats it.
        let said = "SELECT l.session,l.seq,l.body FROM psyche_session.lines l
            WHERE l.body LIKE '%' || $1 || '%' ORDER BY l.session,l.seq LIMIT 1";
        let said = source.db.query_one(said, &[&MEMORY]).await.unwrap();
        let (session, seq): (i64, i64) = (said.get(0), said.get(1));
        let write = async |body: &str| {
            let sql = "WITH line AS (UPDATE psyche_session.lines SET body=$3
                    WHERE session=$1 AND seq=$2)
                UPDATE psyche_session.sessions SET edition=edition+1 WHERE id=$1";
            let params: [&(dyn ToSql + Sync); 3] = [&session, &seq, &body];
            assert_eq!(source.db.execute(sql, &params).await.unwrap(), 1);
        };
        home.find("one", "first", MEMORY);

        // The same person in another folder has another journal.
        let other = Home::new(&source, &[OTHER]);
        let (sent, _) = other.find("one", "first", OTHER);
        assert!(!sent.contains(MEMORY), "{sent}");
        assert!(!home.ask("two", "first").0.contains(OTHER));

        // Another model starts this folder over and leaves the other alone.
        let kept = source.versions(OTHER).await;
        let (_, log) = home.find("three", "second", MEMORY);
        assert!(log.contains(&format!("STORED {MEMORY}")), "{log}");
        assert!(!log.contains(NOTICE), "{log}");
        assert_eq!(source.versions(OTHER).await, kept);

        // A session that cannot be read leaves the index and returns repaired.
        write("damaged").await;
        assert!(!home.ask("lost", "second").0.contains(MEMORY));
        write(said.get(2)).await;
        home.find("back", "second", MEMORY);

        // So does a model of another width, in the same database.
        let (_, log) = home.find("four", "wide", MEMORY);
        assert!(log.contains(&format!("STORED {MEMORY}")), "{log}");
        assert!(!log.contains(NOTICE), "{log}");
        assert_eq!(source.versions(OTHER).await, kept);
        let (_, log) = other.find("five", "first", OTHER);
        assert!(!log.contains("STORED"), "{log}");
        let (_, log) = home.find("six", "second", MEMORY);
        assert!(log.contains(&format!("STORED {MEMORY}")), "{log}");
    })
    .await;
}

/// What one index still lacks for the standing documents.
const GAPS: &str = "SELECT count(*) FILTER (WHERE embedding IS NULL),
    count(*) FILTER (WHERE NOT shadowed) FROM psyche_atropos.docs WHERE NOT fallen";

#[tokio::test]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18 with pgvector"]
async fn the_local_index_stands_in_for_a_service_and_forgets_with_it() {
    postgres::databases(|source, _| async move {
        let home = Home::new(&source, &[MEMORY, OTHER]);
        let gaps = async || {
            let row = source.db.query_one(GAPS, &[]).await.unwrap();
            (row.get::<_, i64>(0), row.get::<_, i64>(1))
        };
        let held = async || {
            let sql = "SELECT embedding_model,shadow_model FROM psyche_atropos.marks";
            let row = source.db.query_one(sql, &[]).await.unwrap();
            (row.get::<_, String>(0), row.get::<_, Option<String>>(1))
        };
        home.find("first", "local", MEMORY);
        assert_eq!(held().await, ("local".into(), None));

        // The service takes the main index. The local vectors move aside and
        // are not made again.
        let (_, log) = home.find("joined", "remote", MEMORY);
        assert_eq!(log.matches(&format!("STORED {MEMORY}")).count(), 1, "{log}");
        assert_eq!(held().await, ("remote".into(), Some("local".into())));

        // An outage, and then a session without the key, find it by meaning.
        // Neither touches what the service made.
        let sql =
            "SELECT md5(string_agg(embedding::text,',' ORDER BY ref)) FROM psyche_atropos.docs
            WHERE body->>'text' IN ($1,$2)";
        let made = async || {
            let row = source.db.query_one(sql, &[&MEMORY, &OTHER]).await.unwrap();
            row.get::<_, Option<String>>(0)
        };
        let before = made().await;
        assert!(before.is_some());
        for (session, model) in [("away", "outage"), ("keyless", "local")] {
            let (_, log) = home.find(session, model, MEMORY);
            assert!(!log.contains("STORED") && !log.contains(NOTICE), "{log}");
        }
        assert_eq!(made().await, before);
        assert_eq!(held().await, ("remote".into(), Some("local".into())));
        assert!(gaps().await.0 > 0);

        // Back again, the service makes only what it missed.
        let (_, log) = home.find("back", "remote", MEMORY);
        assert!(!log.contains("STORED"), "{log}");
        assert_eq!(made().await, before);

        // What is forgotten leaves both indexes, also while the service is away.
        home.talk("day-0", &home.forget("day-0", "granite countertop"));
        let left = "SELECT count(*) FROM psyche_atropos.shadow_vectors s
            JOIN psyche_atropos.docs d USING(owner,ref) WHERE d.fallen";
        let left: i64 = source.db.query_one(left, &[]).await.unwrap().get(0);
        assert_eq!(left, 0);
        for (session, model) in [("after", "outage"), ("later", "local"), ("end", "remote")] {
            let (sent, log) = home.ask(session, model);
            assert!(!sent.contains("granite"), "{sent}");
            assert!(!log.contains(NOTICE), "{log}");
        }
    })
    .await;
}

/// A service whose vectors put the memory beside the question, until it is down.
fn service(down: &Arc<AtomicBool>) -> MockGateway {
    let server = MockGateway::answering(|_| Reply::Status(404, String::new()));
    let down = down.clone();
    server.embeddings_answered(move |request| {
        if down.load(Relaxed) {
            return Reply::Status(503, String::new());
        }
        psys_mock_gateway::lanes::opengateway(request, |text| {
            let near = text.ends_with(QUESTION) || text == MEMORY;
            [if near { 1.0 } else { -1.0 }, 0.0]
        })
    });
    server
}

/// How often the service was asked for the vector of the memory.
fn stored(service: &MockGateway) -> usize {
    let sent = service.embedding_requests();
    let texts = sent.iter().flat_map(|r| r.body["input"].as_array());
    texts.flatten().filter(|text| *text == MEMORY).count()
}

impl Home<'_> {
    /// Ask in a new conversation, through the shipped command.
    fn ask_remote(&self, session: &str, service: &MockGateway) -> (String, String) {
        let gateway = Gateway::routed(1000, |_| Some(answer("DONE")));
        let mut command = binary();
        self.command(&mut command, gateway.base_url());
        let output = command
            .env("OPENGATEWAY_API_KEY", "opengateway-secret-0001")
            .env("OPENGATEWAY_BASE_URL", service.base_url())
            .env("PSYCHE_JUDGE_MODEL", "off")
            .envs(std::env::var_os(CACHE).map(|cache| (CACHE, cache)))
            .args(arguments("run", session, "moirai", &[QUESTION]))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{log}");
        let requests = gateway.requests();
        let chat = |r: &&Value| r["text"]["format"].is_null();
        let chat = requests.iter().find(chat).unwrap();
        (chat["input"].to_string(), log)
    }

    fn find_remote(&self, session: &str, service: &MockGateway) -> String {
        for attempt in 0..3 {
            let (sent, log) = self.ask_remote(&format!("{session}-{attempt}"), service);
            if sent.contains(MEMORY) {
                return log;
            }
        }
        panic!("the service never found the memory");
    }
}

#[tokio::test]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18 with pgvector"]
async fn an_index_of_the_service_outlives_an_outage_and_joins_an_open_session() {
    postgres::databases(|source, _| async move {
        let home = Home::new(&source, &[MEMORY]);
        home.find("local", "first", MEMORY);
        let down = Arc::new(AtomicBool::new(false));
        let service = service(&down);

        // While another session uses the local index, this one joins it. No
        // memory is sent for an index of its own.
        let gateway = Gateway::routed(1000, |_| Some(answer("DONE")));
        let mut command = binary();
        home.command(&mut command, gateway.base_url());
        let mut open = command
            .env("PSYCHE_EMBED_MODEL", "off")
            .env("PSYCHE_JUDGE_MODEL", "off")
            .env("PSYCHE_ENGINES", "moirai")
            .args(["rpc", "--model", "fixture", "--session", "open"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut told = BufReader::new(open.stdout.take().unwrap());
        let line = json!({"type":"prompt","id":1,"text":"Good morning."});
        writeln!(open.stdin.as_mut().unwrap(), "{line}").unwrap();
        let mut seen = String::new();
        while !seen.contains("DONE") {
            assert_ne!(told.read_line(&mut seen).unwrap(), 0, "{seen}");
        }
        let (_, log) = home.ask_remote("joined", &service);
        assert!(!log.contains(NOTICE), "{log}");
        assert_eq!(stored(&service), 0);
        drop(open.stdin.take());
        let mut rest = String::new();
        told.read_to_string(&mut rest).unwrap();
        assert!(open.wait().unwrap().success());

        // Alone, it starts the folder over with the wider vectors.
        let log = home.find_remote("remote", &service);
        assert!(!log.contains(NOTICE), "{log}");
        assert_eq!(stored(&service), 1);
        let kept = source.versions(MEMORY).await;
        let sizes = "SELECT DISTINCT dims FROM psyche_atropos.docs WHERE dims IS NOT NULL";
        let sizes = source.db.query(sizes, &[]).await.unwrap();
        let sizes: Vec<i32> = sizes.iter().map(|row| row.get(0)).collect();
        assert_eq!(sizes, [2048]);

        // An outage leaves those vectors alone and the next session uses them.
        down.store(true, Relaxed);
        let (sent, log) = home.ask_remote("outage", &service);
        assert!(
            log.contains("Until it answers, memories are found"),
            "{log}"
        );
        // With the shipped local model, its own index finds the memory.
        if std::env::var_os(CACHE).is_some() {
            assert!(sent.contains(MEMORY), "{sent}");
        }
        assert!(!log.contains(NOTICE), "{log}");
        assert_eq!(source.versions(MEMORY).await, kept);
        down.store(false, Relaxed);
        home.find_remote("back", &service);
        assert_eq!(stored(&service), 1);
        assert_eq!(source.versions(MEMORY).await, kept);
        // What was said during the outage has its vector now.
        let lacking = "SELECT count(*) FROM psyche_atropos.docs
            WHERE embedding IS NULL AND NOT fallen AND body->>'session' LIKE '%outage%'";
        let lacking: i64 = source.db.query_one(lacking, &[]).await.unwrap().get(0);
        assert_eq!(lacking, 0);
    })
    .await;
}
