// SPDX-License-Identifier: AGPL-3.0-only
use std::process::Command;

use psys_ledger_pg::PostgresSeat;
use psys_storage::{
    forge::{Forge, Kind},
    large_files::Sha256,
    recovery::Ledger,
};
use sha2::Digest;
use std::{fs, os::unix::fs::PermissionsExt, process::Output};
use tokio_postgres::{Client, Config, NoTls};

fn psyche() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_psyche"));
    command
        .env_clear()
        .env("PSYCHE_POSTGRES_PROGRAMS", "")
        .env("PATH", std::env::var_os("PATH").unwrap());
    command
}

#[test]
fn no_implicit_backups() {
    let out = psyche().args(["backup", "due"]).output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("disabled"));
    assert!(
        !psyche()
            .args(["backup", "run"])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn a_rollback_never_moves_the_home_with_the_database_in_it() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let home = root.join("all/home");
    for path in ["sets", "state", "ledger", "all/home/postgres/data"] {
        fs::create_dir_all(root.join(path)).unwrap();
    }
    fs::write(home.join("postgres/data/PG_VERSION"), "18").unwrap();
    let linked = root.join("linked");
    std::os::unix::fs::symlink(&home, &linked).unwrap();
    let database = home.join("postgres");
    let cluster = database.join("data");
    for data in [&home, &root.join("all"), &linked, &database, &cluster] {
        let settings = serde_json::json!({
            "backups":root.join("sets"),"state":root.join("state"),"ledger":root.join("ledger"),
            "data":data,"sessions":data.join("sessions"),"interval_seconds":3600,"keep":2
        });
        let config = root.join("recovery.json");
        fs::write(&config, settings.to_string()).unwrap();
        let out = psyche()
            .arg("rollback")
            .env("PSYCHE_HOME", &home)
            .env("PSYCHE_RECOVERY", &config)
            .env("PSYCHE_SEAT_POSTGRES", "managed")
            .output()
            .unwrap();
        failure(out, "would move the managed database");
        assert!(home.join("postgres/data/PG_VERSION").exists());
        assert!(!home.join("postgres/run").exists());
    }
}

async fn connect(config: &Config) -> Client {
    let (client, driver) = config.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    client
}

type Sent = std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>>;

/// An empty bucket that takes files.
async fn bucket() -> (String, Sent) {
    let sent = Sent::default();
    let kept = sent.clone();
    let app = axum::Router::new().fallback(
        move |method: axum::http::Method, uri: axum::http::Uri, body: axum::body::Bytes| {
            let kept = kept.clone();
            async move {
                if method != axum::http::Method::PUT {
                    return axum::http::StatusCode::NOT_FOUND;
                }
                let mut kept = kept.lock().unwrap();
                kept.insert(uri.path().to_owned(), body.to_vec());
                axum::http::StatusCode::OK
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/files", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (address, sent)
}

fn success(out: Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn failure(out: Output, part: &str) {
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && error.contains(part),
        "expected {part}, received {error}"
    );
}

fn check_no_key(path: &std::path::Path) {
    for entry in fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            check_no_key(&path);
        } else {
            let key = b"sentinel-never-archive";
            assert!(!fs::read(path).unwrap().windows(key.len()).any(|w| w == key));
        }
    }
}

fn hash(bytes: &[u8]) -> String {
    Sha256(sha2::Sha256::digest(bytes).into()).to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
async fn operator_round_trip() {
    let url = std::env::var("PSYCHE_RECOVERY_TEST_URL").unwrap();
    let admin = connect(&url.parse().unwrap()).await;
    let names = ["live", "target"].map(|kind| format!("operator_{}_{kind}", std::process::id()));
    let mut urls = Vec::new();
    for name in &names {
        admin
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .await
            .unwrap();
        let address = format!("{}/{name}", url.rsplit_once('/').unwrap().0);
        let config: Config = address.parse().unwrap();
        PostgresSeat::prepare(config.clone()).await.unwrap();
        let mut db = connect(&config).await;
        psys_storage::products::migrate(
            &mut db,
            "lab",
            &std::collections::BTreeMap::from([(
                "product_lab".into(),
                vec!["CREATE TABLE notes (body text)".into()],
            )]),
        )
        .await
        .unwrap();
        db.batch_execute(
            "CREATE SCHEMA lab;
             CREATE TABLE lab.chat(seat bigint, source text, message text);
             CREATE TABLE lab.permissions(allowed boolean);
             CREATE TABLE lab.work(step int);
             CREATE TABLE lab.dates(due date);
             CREATE TABLE lab.files(seat bigint,source text,bucket text,sha256 text,size bigint);",
        )
        .await
        .unwrap();
        urls.push(address);
    }
    let result = tokio::spawn(exercise(urls)).await;
    for name in names {
        admin
            .batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)"))
            .await
            .unwrap();
    }
    result.unwrap();
}

async fn exercise(urls: Vec<String>) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for path in ["state", "ledger", "sets", "data", "data/files"] {
        fs::create_dir(root.join(path)).unwrap();
    }
    let config = root.join("recovery.json");
    fs::write(&config, serde_json::json!({
        "backups":root.join("sets"),"ledger":root.join("ledger"),"state":root.join("state"),
        "data":root.join("data"),"interval_seconds":3600,"keep":2,
        "tables":[["lab.chat","conversation"],["lab.permissions","permission"],["lab.work","unfinished"],
                  ["lab.dates","schedule"],["lab.files","files"]]
    }).to_string()).unwrap();
    let installed = root.join("psyche");
    fs::copy(env!("CARGO_BIN_EXE_psyche"), &installed).unwrap();
    let command = |args: &[&str]| {
        let mut command = Command::new(&installed);
        command
            .env_clear()
            .env("PSYCHE_POSTGRES_PROGRAMS", "")
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("PSYCHE_HOME", root.join("data"))
            .env("PSYCHE_RECOVERY", &config)
            .env("PSYCHE_SEAT_STORAGE", "")
            .env("PSYCHE_SEAT_POSTGRES", &urls[0])
            .env("PSYCHE_TARGET_POSTGRES", &urls[1])
            .env("ICARUS_API_KEY", "sentinel-never-archive")
            .args(args)
            .current_dir(root);
        command
    };
    let invoke = |args: &[&str]| tokio::task::block_in_place(|| command(args).output().unwrap());
    success(invoke(&["backup", "init"]));
    let checkpoint = root.join("state/checkpoint");
    let saved = fs::read(&checkpoint).unwrap();
    fs::remove_file(&checkpoint).unwrap();
    failure(invoke(&["backup", "init"]), "ledger");
    assert!(!checkpoint.exists());
    fs::write(&checkpoint, saved).unwrap();
    let source: Config = urls[0].parse().unwrap();
    let (mut db, driver) = source.connect(NoTls).await.unwrap();
    let closed = tokio::spawn(driver);
    db.batch_execute(
        "INSERT INTO psyche_seat.seats(name) VALUES ('lab');
        INSERT INTO psyche_seat.sources VALUES (1,'gone',1,NULL),(1,'keep',1,NULL);
        INSERT INTO lab.chat VALUES (1,'gone','forgotten'),(1,'keep','intact');
        INSERT INTO psyche_product.access VALUES (0,'lab','lab');
        INSERT INTO product_lab.notes VALUES (1,'gone','forget this'),(1,'keep','a note');
        INSERT INTO lab.permissions VALUES (true); INSERT INTO lab.work VALUES (4);
        INSERT INTO lab.dates VALUES ('2030-01-01');",
    )
    .await
    .unwrap();
    for (id, bytes) in [("gone", "old attachment"), ("keep", "a letter")] {
        let key = hash(bytes.as_bytes());
        fs::write(root.join("data/files").join(&key), bytes).unwrap();
        db.execute(
            "INSERT INTO lab.files VALUES (1,$1,'files',$2,$3)",
            &[&id, &key, &(bytes.len() as i64)],
        )
        .await
        .unwrap();
    }
    let log = Ledger::open_tracked(&root.join("ledger"), &root.join("state/checkpoint")).unwrap();
    let git = Forge::new(root.join("data/git"), log.clone());
    git.create(&mut db, "lab", Kind::Code, None).await.unwrap();
    let mut branch = git.checkout(&db, "lab", "main", None).await.unwrap();
    branch.write("keep", b"the original").unwrap();
    branch
        .write_from(&db, "secret", b"forgotten text", "lab", "gone")
        .await
        .unwrap();
    branch.commit().unwrap();
    branch.push(&mut db).await.unwrap();
    // The long-running schedule must fire again without a second invocation.
    let watch_config = root.join("watch.json");
    let mut watch: serde_json::Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    watch["interval_seconds"] = 1.into();
    fs::write(&watch_config, watch.to_string()).unwrap();
    let mut watcher = command(&["backup", "watch"])
        .env("PSYCHE_RECOVERY", watch_config)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pipe = watcher.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        for line in BufReader::new(pipe).lines().take(2) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let ids = (0..2)
        .map(|_| receive.recv_timeout(std::time::Duration::from_secs(30)))
        .collect::<Result<Vec<_>, _>>();
    watcher.kill().unwrap();
    watcher.wait().unwrap();
    let mut ids = ids.unwrap().into_iter().map(Result::unwrap);
    let first = ids.next().unwrap();
    let second = ids.next().unwrap();
    assert_ne!(first, second);
    let latest_copy = root.join("sets").join(&second).join("lab.work.copy");
    let saved = fs::read(&latest_copy).unwrap();
    fs::write(&latest_copy, "wrong").unwrap();
    failure(invoke(&["backup", "due"]), "lab.work.copy");
    failure(invoke(&["backup", "due"]), "lab.work.copy");
    fs::write(&latest_copy, saved).unwrap();
    assert_eq!(success(invoke(&["backup", "due"])), "not due");
    let set = success(invoke(&["backup", "run"]));
    db.batch_execute(
        "UPDATE lab.chat SET message='later' WHERE source='keep';
        UPDATE lab.permissions SET allowed=false; UPDATE lab.dates SET due='2031-02-03'",
    )
    .await
    .unwrap();
    branch.write("keep", b"later").unwrap();
    branch.commit().unwrap();
    branch.push(&mut db).await.unwrap();
    let latest = success(invoke(&["backup", "run"]));
    assert_eq!(
        success(invoke(&["backup", "list"])),
        format!("{set}\n{latest}")
    );
    assert!(!root.join("sets").join(first).exists());
    let archive = root.join("sets").join(&set);
    success(invoke(&["verify", &set]));
    check_no_key(&archive);
    let dest = root.join("restored");
    let restore = ["restore", &set, dest.to_str().unwrap()];
    let sessions = archive.join("sessions");
    let original = fs::read(&sessions).unwrap();
    fs::write(&sessions, "changed").unwrap();
    failure(invoke(&restore), "sessions");
    assert!(!dest.exists());
    fs::write(&sessions, original).unwrap();
    let chat = archive.join("lab.chat.copy");
    let bytes = fs::read(&chat).unwrap();
    fs::write(&chat, "broken").unwrap();
    failure(invoke(&restore), "lab.chat.copy");
    assert!(!dest.exists());
    fs::write(&chat, bytes).unwrap();

    let candidate = root.join("next");
    let bad = br#"#!/bin/sh
case "$0" in */new) echo 'psyche 2.0' ;; *) exit 1 ;; esac
"#;
    fs::write(&candidate, bad).unwrap();
    fs::set_permissions(&candidate, fs::Permissions::from_mode(0o755)).unwrap();
    let version = success(invoke(&["--version"]));
    let update = |checksum: &str| invoke(&["update", candidate.to_str().unwrap(), checksum]);
    failure(invoke(&restore), "database in use");
    assert!(!dest.exists());
    failure(
        command(&["update", candidate.to_str().unwrap(), &hash(bad)])
            .env("PSYCHE_HOME", root.join("elsewhere"))
            .output()
            .unwrap(),
        "data/sessions",
    );
    failure(update(&hash(bad)), "database in use");
    drop(db);
    closed.await.unwrap().unwrap();
    failure(update(&"0".repeat(64)), "SHA-256");
    assert_eq!(success(invoke(&["--version"])), version);
    let file = root.join("data/files").join(hash(b"a letter"));
    fs::remove_file(&file).unwrap();
    failure(update(&hash(bad)), "files/");
    assert_eq!(success(invoke(&["--version"])), version);
    fs::write(file, b"a letter").unwrap();
    failure(update(&hash(bad)), "health");
    assert_eq!(success(invoke(&["--version"])), version);
    let ledger = root.join("ledger/recovery.log");
    let witness = root.join("ledger/recovery.head");
    let old = (fs::read(&ledger).unwrap(), fs::read(&witness).unwrap());
    let writer = PostgresSeat::open(source.clone(), "lab")
        .await
        .unwrap()
        .with_withdrawal_log(move |id, seat, root| log.withdraw(id, seat, root));
    writer.withdraw("gone").await.unwrap();
    drop(writer);
    let current = (fs::read(&ledger).unwrap(), fs::read(&witness).unwrap());
    fs::write(&ledger, old.0).unwrap();
    fs::write(&witness, old.1).unwrap();
    failure(invoke(&restore), "ledger");
    assert!(!dest.exists());
    fs::write(&ledger, current.0).unwrap();
    fs::write(&witness, current.1).unwrap();
    // The external store is away when its turn comes. The same command goes on.
    let external = |address: &str| {
        let mut command = command(&restore);
        command
            .env("PSYCHE_LARGE_FILES", address)
            .env("PSYCHE_LARGE_FILES_KEY_ID", "id")
            .env("PSYCHE_LARGE_FILES_SECRET", "secret");
        tokio::task::block_in_place(|| command.output().unwrap())
    };
    failure(external("http://127.0.0.1:1/files"), "same command again");
    assert!(dest.exists());
    failure(invoke(&restore), "new folder");
    let (bucket, sent) = bucket().await;
    success(external(&bucket));
    let letter = format!("/files/{}", hash(b"a letter"));
    assert_eq!(sent.lock().unwrap()[&letter], b"a letter");
    failure(external(&bucket), "new folder");
    let preview = success(invoke(&["restore", "inspect"]));
    for change in [
        "lab.permissions",
        "false",
        "true",
        "lab.dates",
        "2031-02-03",
        "2030-01-01",
    ] {
        assert!(preview.contains(change), "{preview}");
    }
    let without_source = success(
        command(&["restore", "inspect"])
            .env_remove("PSYCHE_SEAT_POSTGRES")
            .output()
            .unwrap(),
    );
    assert!(without_source.contains("Original database unavailable"));
    assert!(without_source.contains("2030-01-01"));
    assert!(!without_source.contains("2031-02-03"));
    let token = preview.split_whitespace().last().unwrap();
    failure(invoke(&["restore", "confirm", "wrong"]), "review");
    let db = connect(&urls[1].parse().unwrap()).await;
    let row = db
        .query_one("SELECT message FROM lab.chat", &[])
        .await
        .unwrap();
    assert_eq!(row.get::<_, String>(0), "intact");
    let note = db
        .query_one("SELECT body FROM product_lab.notes", &[])
        .await
        .unwrap();
    assert_eq!(note.get::<_, String>(0), "a note");
    // Role bindings belong to the destination host.
    assert!(
        db.query("TABLE psyche_product.access", &[])
            .await
            .unwrap()
            .is_empty()
    );
    // A late producer cannot repopulate a withdrawn row after publication.
    let late = db
        .batch_execute("INSERT INTO lab.chat VALUES (1,'gone','late copy')")
        .await
        .unwrap_err();
    assert_eq!(
        late.as_db_error().unwrap().message(),
        "copy source unavailable"
    );
    assert_eq!(
        fs::read(dest.join("files").join(hash(b"a letter"))).unwrap(),
        b"a letter"
    );
    assert!(!dest.join("files").join(hash(b"old attachment")).exists());
    let log = Ledger::open_tracked(&root.join("ledger"), &root.join("state/checkpoint")).unwrap();
    assert!(log.pending_review().unwrap().is_some());
    let restored = Forge::new(dest.join("git"), log);
    let branch = restored.checkout(&db, "lab", "main", None).await.unwrap();
    assert_eq!(branch.read("keep").await.unwrap(), b"the original");
    // A file in Git stays until someone deletes it, whatever its source.
    assert_eq!(branch.read("secret").await.unwrap(), b"forgotten text");
    failure(invoke(&restore), "new folder");
    drop(db);
    let changed = connect(&source).await;
    changed
        .batch_execute("UPDATE lab.dates SET due='2032-03-04'")
        .await
        .unwrap();
    drop(changed);
    failure(invoke(&["restore", "confirm", token]), "review");
    let preview = success(invoke(&["restore", "inspect"]));
    success(invoke(&[
        "restore",
        "confirm",
        preview.split_whitespace().last().unwrap(),
    ]));
    assert!(
        Ledger::open_tracked(&root.join("ledger"), &checkpoint)
            .unwrap()
            .pending_review()
            .unwrap()
            .is_none()
    );
    let acceptable = b"#!/bin/sh\necho 'psyche 2.0'\n";
    fs::write(&candidate, acceptable).unwrap();
    success(update(&hash(acceptable)));
    assert_eq!(success(invoke(&["--version"])), "psyche 2.0");
}

const SECRET: &str = "marigoldSafeCode7731";
const KEPT: &str = "lighthouseTour2204";

/// Every row of every table, as the database itself would export it.
async fn dump(db: &Client) -> String {
    let mut text = String::new();
    let tables = db
        .query(
            "SELECT format('%I.%I',schemaname,tablename) FROM pg_tables
             WHERE schemaname NOT IN ('pg_catalog','information_schema') ORDER BY 1",
            &[],
        )
        .await
        .unwrap();
    for table in tables {
        let table: &str = table.get(0);
        for row in db
            .query(&format!("SELECT t::text FROM {table} t"), &[])
            .await
            .unwrap()
        {
            text.push_str(&format!("{table} {}\n", row.get::<_, &str>(0)));
        }
    }
    text
}

fn holds(path: &std::path::Path, text: &str) -> bool {
    if path.is_dir() {
        return fs::read_dir(path)
            .unwrap()
            .any(|entry| holds(&entry.unwrap().path(), text));
    }
    fs::read(path)
        .unwrap()
        .windows(text.len())
        .any(|part| part == text.as_bytes())
}

// Two products that are not Psyche declare tables. Nothing here tells storage
// how to back up, restore or forget them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
async fn a_second_product_gets_the_same_backup_restore_and_forgetting() {
    let url = std::env::var("PSYCHE_RECOVERY_TEST_URL").unwrap();
    let admin = connect(&url.parse().unwrap()).await;
    let names = ["live", "target"].map(|kind| format!("products_{}_{kind}", std::process::id()));
    let mut urls = Vec::new();
    for name in &names {
        admin
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .await
            .unwrap();
        urls.push(format!("{}/{name}", url.rsplit_once('/').unwrap().0));
    }
    let result = tokio::spawn(two_products(urls)).await;
    for name in names {
        admin
            .batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)"))
            .await
            .unwrap();
    }
    result.unwrap();
}

async fn two_products(urls: Vec<String>) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for path in ["state", "ledger", "sets", "data"] {
        fs::create_dir(root.join(path)).unwrap();
    }
    let config = root.join("recovery.json");
    let settings = |tables: serde_json::Value| {
        serde_json::json!({
            "backups":root.join("sets"),"ledger":root.join("ledger"),"state":root.join("state"),
            "data":root.join("data"),"interval_seconds":3600,"keep":9,"tables":tables
        })
        .to_string()
    };
    // The desk still has tables of its own, from before it declared any.
    fs::write(
        &config,
        settings(serde_json::json!([
            ["desk.chat", "conversation"],
            ["desk.permissions", "permission"],
            ["desk.work", "unfinished"],
            ["desk.dates", "schedule"]
        ])),
    )
    .unwrap();
    let declare = |schema: &str, name: &str, statements: &[&str]| {
        let folder = root.join(schema);
        fs::create_dir_all(&folder).unwrap();
        let list: String = statements
            .iter()
            .map(|sql| format!("    - {sql}\n"))
            .collect();
        let schemas = if statements.is_empty() {
            String::new()
        } else {
            format!("schemas:\n  product_{schema}:\n{list}")
        };
        fs::write(
            folder.join("product.yaml"),
            format!(
                "format: unstable-1\nname: {name}\nmade_for: {}\n{schemas}",
                env!("CARGO_PKG_VERSION")
            ),
        )
        .unwrap();
        folder
    };
    let harbor = declare("harbor", "Harbor", &["CREATE TABLE berths (note text)"]);
    let clinic = declare(
        "clinic",
        "2nd Clinic-서울",
        &["CREATE TABLE visits (note text, day bigint)"],
    );
    let run = |product: Option<&std::path::Path>, live: &str, args: &[&str]| {
        let mut command = psyche();
        command
            .env("PSYCHE_HOME", root.join("data"))
            .env("PSYCHE_RECOVERY", &config)
            .env("PSYCHE_SEAT_STORAGE", "")
            .env("PSYCHE_SEAT_POSTGRES", live)
            .env("PSYCHE_TARGET_POSTGRES", &urls[1])
            .args(args)
            .current_dir(root);
        if let Some(folder) = product {
            command.env("PSYCHE_PRODUCT", folder);
        }
        tokio::task::block_in_place(|| command.output().unwrap())
    };
    success(run(Some(&harbor), &urls[0], &["migrate"]));
    // Removing the last namespace cannot bypass the installed history.
    declare("harbor", "Harbor", &[]);
    failure(
        run(Some(&harbor), &urls[0], &["migrate"]),
        "invalid product table registration",
    );
    // A differently cased name cannot claim the same table, even with identical SQL.
    declare("harbor", "harbor", &["CREATE TABLE berths (note text)"]);
    failure(run(Some(&harbor), &urls[0], &["migrate"]), "product_harbor");
    success(run(Some(&clinic), &urls[0], &["migrate"]));
    // A later version of one product leaves the other one alone. A rewritten
    // past is refused.
    declare("harbor", "Harbor", &["CREATE TABLE berths (other text)"]);
    failure(run(Some(&harbor), &urls[0], &["migrate"]), "product_harbor");
    declare(
        "harbor",
        "Harbor",
        &[
            "CREATE TABLE berths (note text)",
            "ALTER TABLE berths ADD COLUMN boat text",
        ],
    );
    for _ in 0..2 {
        success(run(Some(&harbor), &urls[0], &["migrate"]));
    }

    let desk = "CREATE SCHEMA desk;
        CREATE TABLE desk.chat(seat bigint, source text, message text);
        CREATE TABLE desk.permissions(allowed boolean);
        CREATE TABLE desk.work(step int);
        CREATE TABLE desk.dates(due date);";
    let live = connect(&urls[0].parse().unwrap()).await;
    live.batch_execute(desk).await.unwrap();
    success(run(None, &urls[0], &["backup", "init"]));
    let log = Ledger::open_tracked(&root.join("ledger"), &root.join("state/checkpoint")).unwrap();
    let seat = PostgresSeat::open(urls[0].parse().unwrap(), "desk")
        .await
        .unwrap()
        .with_withdrawal_log(move |id, seat, root| log.withdraw(id, seat, root));
    assert_eq!(seat.product_seat_id(), 1);
    live.batch_execute(&format!(
        "INSERT INTO psyche_seat.sources VALUES (1,'told',1,NULL),(1,'asked',1,NULL),
            (1,'record:1',1,NULL),(1,'record:2',1,NULL);
         UPDATE psyche_seat.seats SET last_record=2;
         INSERT INTO psyche_seat.records VALUES
            (1,1,'mind','{{desk,person,agent}}','a','note',1,'{SECRET}','{{told}}','{{1}}'),
            (1,2,'mind','{{desk,person,agent}}','b','note',1,'{KEPT}','{{asked}}','{{1}}');
         INSERT INTO psyche_seat.edges VALUES (1,'told',1),(1,'asked',2);
         INSERT INTO psyche_seat.memories VALUES
            (1,'agent','desk','told',1,false,true,'{{\"memory\":{{\"text\":\"{SECRET}\"}}}}'),
            (1,'agent','desk','asked',1,false,true,'{{\"memory\":{{\"text\":\"{KEPT}\"}}}}');
         INSERT INTO desk.chat VALUES (1,'told','{SECRET}'),(1,'asked','{KEPT}');
         INSERT INTO product_harbor.berths VALUES (1,'told','{SECRET}','a'),(1,'asked','{KEPT}','b');
         INSERT INTO product_clinic.visits VALUES (1,'record:1','{SECRET}',1),(1,'record:2','{KEPT}',2);"
    ))
    .await
    .unwrap();
    let tables = [
        "psyche_seat.records",
        "psyche_seat.memories",
        "desk.chat",
        "product_harbor.berths",
        "product_clinic.visits",
    ];
    let check = |text: String, forgotten: bool| {
        for table in tables {
            let rows: Vec<_> = text.lines().filter(|l| l.starts_with(table)).collect();
            assert!(rows.iter().any(|r| r.contains(KEPT)), "{table} lost a row");
            assert_eq!(
                rows.iter().any(|r| r.contains(SECRET)),
                !forgotten,
                "{table}"
            );
        }
        assert_eq!(text.contains(SECRET), !forgotten);
    };
    check(dump(&live).await, false);
    let set = success(run(None, &urls[0], &["backup", "run"]));
    for table in tables {
        let copy = root.join("sets").join(&set).join(format!("{table}.copy"));
        assert!(holds(&copy, SECRET), "{table} is missing from the backup");
    }

    seat.withdraw("told").await.unwrap();
    check(dump(&live).await, true);
    let later = success(run(None, &urls[0], &["backup", "run"]));
    assert!(!holds(&root.join("sets").join(later), SECRET));
    drop((seat, live));

    // The restore declares its own product. The host declares any other first.
    success(run(Some(&clinic), &urls[1], &["migrate"]));
    let target = connect(&urls[1].parse().unwrap()).await;
    target.batch_execute(desk).await.unwrap();
    drop(target);
    let dest = root.join("restored");
    success(run(
        Some(&harbor),
        &urls[0],
        &["restore", &set, dest.to_str().unwrap()],
    ));
    let target = connect(&urls[1].parse().unwrap()).await;
    check(dump(&target).await, true);
    for word in [SECRET, KEPT] {
        let found: i64 = target
            .query_one(
                &format!(
                    "SELECT count(*) FROM psyche_seat.memories WHERE payload IS NOT NULL
                     AND to_tsvector('simple',{}) @@ plainto_tsquery('simple',$1)",
                    psys_storage::schema::MEMORY_TERMS
                        .replace("@text@", "payload->'memory'->>'text'")
                ),
                &[&word],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(found, i64::from(word == KEPT));
    }
    for sql in [
        "INSERT INTO product_harbor.berths VALUES (1,'told','late','a')",
        "INSERT INTO product_clinic.visits VALUES (1,'record:1','late',1)",
        "INSERT INTO desk.chat VALUES (1,'told','late')",
    ] {
        assert!(target.batch_execute(sql).await.is_err(), "{sql}");
    }
    for folder in ["data", "ledger", "state", "restored"] {
        assert!(!holds(&root.join(folder), SECRET), "{folder}");
    }
}
