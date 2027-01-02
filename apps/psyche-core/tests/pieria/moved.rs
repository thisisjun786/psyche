// SPDX-License-Identifier: AGPL-3.0-only
//! A person who never set a database gets the one that Psyche runs, and a folder that
//! began in files goes on in it with everything it knew.
use super::*;
use direct::{FACT, chats, judged, latest, remember, ruling};
use psys_storage::server::Server;
use std::{
    env,
    ffi::OsString,
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

const PROGRAMS: &str = "PSYCHE_POSTGRES_PROGRAMS";
const RULE: &str = "From now on, put commas in every total.";
const QUESTION: &str = "Which centimetres?";

fn programs() -> OsString {
    env::var_os(PROGRAMS).expect(PROGRAMS)
}

/// Nobody chose where the records are kept. The other tests choose files.
fn unchosen() -> (&'static str, OsString) {
    ("PSYCHE_SEAT_STORAGE", OsString::new())
}

struct Chat {
    writer: Gateway,
    rpc: Rpc,
    _judge: Gateway,
}

fn open(root: &Path, session: &str, settings: &[(&str, OsString)]) -> Chat {
    let (writer, judge) = (
        writer(),
        Gateway::routed(1000, |request| Some(ruling(request, true))),
    );
    let mut command = judged(root, &writer, &judge);
    let persona = "name: Mara\nvoice: Tease gently.\n";
    command
        .env("PSYCHE_PRODUCT", extras::product(root, persona))
        .env("PSYCHE_ENGINES", "pieria,moirai,cradle")
        .env("PSYCHE_MIND", "off")
        .env("PSYCHE_ADAPTATION", "2")
        .envs(settings.iter().cloned());
    let rpc = Rpc::open(command, session);
    Chat {
        writer,
        rpc,
        _judge: judge,
    }
}

/// Ask in a new conversation and check that it knows the rule and the fact.
fn knows(root: &Path, session: &str, settings: &[(&str, OsString)]) -> String {
    let mut chat = open(root, session, settings);
    chat.rpc.say(QUESTION);
    let sent = chats(&chat.writer).pop().unwrap().to_string();
    for text in ["put commas in every total", FACT] {
        assert!(sent.contains(text), "{session}: no {text} in {sent}");
    }
    let turn = latest(&chat.writer, QUESTION);
    chat.rpc.close();
    turn
}

fn psyche(root: &Path, settings: &[(&str, OsString)], args: &[&str]) -> String {
    let output = support::binary()
        .current_dir(root)
        .env("PSYCHE_HOME", root)
        .envs(settings.iter().cloned())
        .args(args)
        .output()
        .unwrap();
    let cause = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {cause}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// What a query counts in the database that this home runs.
async fn count(root: &Path, sql: &str) -> i64 {
    let server = Server::new(Path::new(&programs()), &root.join("postgres")).unwrap();
    let held = server.clone();
    let lease = tokio::task::spawn_blocking(move || held.lease());
    let _lease = lease.await.unwrap().unwrap();
    let address = server.connection("psyche");
    let (db, driver) = tokio_postgres::connect(&address, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(driver);
    let sql =
        format!("SELECT set_config('psyche_backend.every_store','on',false), ({sql})::bigint");
    db.query_one(&*sql, &[]).await.unwrap().get(1)
}

fn ending(folder: &Path, end: &str) -> Vec<PathBuf> {
    let mut found = vec![];
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(ending(&path, end));
        } else if path.to_str().unwrap().ends_with(end) {
            found.push(path);
        }
    }
    found
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PSYCHE_POSTGRES_PROGRAMS, the unpacked PostgreSQL archive"]
async fn an_empty_home_begins_in_the_database_that_psyche_runs() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let settings = [(PROGRAMS, programs()), unchosen()];
    let mut chat = open(root, "first", &settings);
    chat.rpc.say(RULE);
    chat.rpc.close();
    let sessions = root.join("sessions");
    assert!(sessions.join("engines.postgres").is_file());
    assert!(!sessions.join("engines.json").exists());
    // Token counts of calls are the one log that always stays in files.
    let logs = ending(&sessions, ".jsonl").into_iter();
    let other: Vec<_> = logs
        .filter(|log| !log.to_str().unwrap().contains("receipts/"))
        .collect();
    assert_eq!(other, [] as [PathBuf; 0]);
    for table in [
        "psyche_session.lines",
        "psyche_seat.records",
        "psyche_corpus.episodes",
    ] {
        let rows = count(root, &format!("SELECT count(*) FROM {table}")).await;
        assert!(rows > 0, "{table}");
    }
    // A person who wants files says so, but not for a folder that has a database.
    let files = [
        (PROGRAMS, programs()),
        ("PSYCHE_SEAT_STORAGE", "file".into()),
    ];
    let output = support::binary()
        .env("PSYCHE_HOME", root)
        .envs(files.iter().cloned())
        .args(["doctor"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let other = tempfile::tempdir().unwrap();
    let mut chat = open(other.path(), "first", &files);
    chat.rpc.say(RULE);
    chat.rpc.close();
    assert!(other.path().join("sessions/engines.json").is_file());
    assert!(!other.path().join("postgres").exists());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PSYCHE_POSTGRES_PROGRAMS, the unpacked PostgreSQL archive"]
async fn a_home_of_files_goes_on_in_the_database_and_comes_back_from_a_backup() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let sessions = root.join("data/sessions");
    fs::create_dir(root.join("data")).unwrap();
    std::os::unix::fs::symlink("data/sessions", root.join("sessions")).unwrap();
    let engines = sessions.join("engines.json");
    remember(&engines).await;
    let mut chat = open(root, "before", &[]);
    chat.rpc.say(RULE);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let due = now.as_millis() as u64 + 3_600_000;
    chat.rpc
        .ask(json!({"type":"promise","promise":"audit","due_ms":due,"text":"Audit report ready."}));
    chat.rpc.say("Thanks.");
    chat.rpc.close();
    let before = fs::read(&engines).unwrap();
    let [reports] = &ending(&sessions, "log.jsonl")[..] else {
        panic!("the promise is not on the clock");
    };
    fs::create_dir(sessions.join("goals")).unwrap();
    fs::write(sessions.join("goals/board.json"), "{}").unwrap();

    // Nothing is set. The installation has PostgreSQL now, and that is all.
    let mut settings = vec![(PROGRAMS, programs()), unchosen()];
    let turn = knows(root, "after", &settings);
    assert!(turn.contains("Audit report ready."), "{turn}");
    assert!(!engines.exists());
    let kept = fs::read(engines.with_added_extension("imported")).unwrap();
    assert_eq!(kept, before);
    assert_eq!(ending(&sessions, ".jsonl.imported").len(), 2);
    assert!(!reports.exists());
    let counts = [
        "SELECT count(*) FROM psyche_seat.journals",
        "SELECT count(*) FROM psyche_seat.records WHERE kind='memory' AND engine='moirai'",
        "SELECT count(*) FROM psyche_backend.rows WHERE key LIKE 'clock/schedule/%'",
        "SELECT count(*) FROM psyche_session.sessions WHERE name='before'",
    ];
    for again in ["again", "once-more"] {
        for sql in counts {
            assert_eq!(count(root, sql).await, 1, "{sql}");
        }
        knows(root, again, &settings);
    }

    // The moved folder is backed up like one that began in the database.
    for folder in ["sets", "state", "ledger"] {
        fs::create_dir(root.join(folder)).unwrap();
    }
    let recovery = |home: &Path, data: &Path| {
        let file = home.join("recovery.json");
        let text = json!({"backups":root.join("sets"), "state":root.join("state"),
            "ledger":root.join("ledger"), "data":data, "sessions":data.join("sessions"),
            "interval_seconds":86400, "keep":2});
        fs::write(&file, text.to_string()).unwrap();
        ("PSYCHE_RECOVERY", file.into_os_string())
    };
    settings.push(recovery(root, &root.join("data")));
    psyche(root, &settings, &["backup", "init"]);
    let set = psyche(root, &settings, &["backup", "run"]);
    psyche(root, &settings, &["verify", &set]);

    let other = tempfile::tempdir().unwrap();
    let other = other.path();
    let data = other.join("data");
    let settings = [
        (PROGRAMS, programs()),
        unchosen(),
        recovery(other, &root.join("data")),
        ("PSYCHE_TARGET_POSTGRES", "managed".into()),
    ];
    psyche(other, &settings, &["restore", &set, data.to_str().unwrap()]);
    let settings = [
        (PROGRAMS, programs()),
        unchosen(),
        recovery(other, &data),
        ("PSYCHE_HOME", other.into()),
    ];
    std::os::unix::fs::symlink("data/sessions", other.join("sessions")).unwrap();
    // The rule holds in its project, so the person goes on in the same work folder.
    let turn = knows(root, "restored", &settings);
    assert!(turn.contains("Audit report ready."), "{turn}");
    for sql in counts {
        assert_eq!(count(other, sql).await, 1, "{sql}");
    }
}
