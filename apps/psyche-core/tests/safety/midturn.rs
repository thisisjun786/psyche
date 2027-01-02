// SPDX-License-Identifier: AGPL-3.0-only
//! Forget the message of a turn that is still running, then kill the program.
//! Look for the words in every stored byte, not only in what is shown.
use crate::{
    conversation::{Core, KEPT, PRIVATE, answer, response, success},
    postgres::{self, Database},
    support::{self, Gateway},
};
use psys_storage::recovery::Ledger;
use psys_types::Entry;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::Stdio,
    sync::mpsc,
    time::Duration,
};

const DIGITS: &str = "839271";
const LIMIT: Duration = Duration::from_secs(10);

fn call(id: &str, tool: &str, args: Value) -> String {
    response(json!({"type":"function_call","call_id":id,"name":tool,"arguments":args.to_string()}))
}

/// Give these replies, then leave the next request without an answer.
fn hanging(replies: Vec<String>) -> (Gateway, mpsc::Receiver<()>) {
    let (tx, reached) = mpsc::channel();
    let mut replies = replies.into_iter();
    let gateway = Gateway::routed(usize::MAX, move |_| {
        let reply = replies.next();
        if reply.is_none() {
            tx.send(()).unwrap();
            loop {
                std::thread::park();
            }
        }
        reply
    });
    (gateway, reached)
}

/// The files that hold the digits, by path below `root`.
fn files(root: &Path) -> BTreeSet<String> {
    fn walk(root: &Path, dir: &Path, found: &mut BTreeSet<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, found);
            } else if String::from_utf8_lossy(&fs::read(&path).unwrap()).contains(DIGITS) {
                let name = path.strip_prefix(root).unwrap();
                found.insert(name.to_str().unwrap().into());
            }
        }
    }
    let mut found = BTreeSet::new();
    walk(root, root, &mut found);
    found
}

impl Database {
    /// The tables that hold the digits, in any column of any row.
    async fn tables(&self) -> BTreeSet<String> {
        let names = self
            .db
            .query(
                "SELECT format('%I.%I', schemaname, tablename) FROM pg_tables
                 WHERE schemaname NOT IN ('pg_catalog', 'information_schema')",
                &[],
            )
            .await
            .unwrap();
        let mut found = BTreeSet::new();
        for name in names {
            let name: String = name.get(0);
            let query = format!("SELECT count(*) FROM {name} t WHERE t::text LIKE '%{DIGITS}%'");
            if self
                .db
                .query_one(&query, &[])
                .await
                .unwrap()
                .get::<_, i64>(0)
                > 0
            {
                found.insert(name);
            }
        }
        found
    }
}

fn clean(gateway: &Gateway) -> Vec<Value> {
    let requests = gateway.requests();
    assert!(!requests.is_empty());
    for request in &requests {
        assert!(!request.to_string().contains(DIGITS), "{request}");
    }
    requests
}

#[tokio::test]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18 with pgvector"]
async fn forgetting_mid_turn_then_restarting_leaves_no_trace() {
    postgres::databases(|source, _| async move {
        let mut source = source;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let log = Ledger::create(root).unwrap();
        log.enroll(&mut source.db).await.unwrap();
        postgres::plan()
            .protect_copies(&mut source.db)
            .await
            .unwrap();
        let home = root.join("home");
        let core = Core::new(home.clone(), &source.url, root, &log);

        // Something independent that must survive.
        let server = Gateway::new(vec![
            call("keep", "remember", json!({"quote":KEPT})),
            answer("Noted."),
        ]);
        success(
            core.run(&server, "turn", "moirai")
                .args(["--allow", "remember", &format!("{KEPT}.")]),
        );

        // One running turn puts the words into a reply, the arguments and
        // the result of a tool, and a memory record.
        let (server, reached) = hanging(vec![
            answer(PRIVATE).replace("]}}", &format!(",{}]}}}}", json!({
                "type":"function_call","call_id":"save","name":"remember",
                "arguments":json!({"quote":PRIVATE}).to_string()}))),
            call("echo", "shell", json!({"command":format!("echo '{PRIVATE}'")})),
        ]);
        let mut turn = core
            .run(&server, "turn", "moirai")
            .args(["--allow", "remember,shell", &format!("{PRIVATE}.")])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        reached.recv_timeout(LIMIT).expect("third request");
        turn.kill().unwrap();
        turn.wait().unwrap();
        let entries = core.entries("turn");
        let last = entries.items.last().unwrap().run;
        let running = || entries.items.iter().filter(|i| i.run == last);
        let seq = running()
            .find(|i| matches!(&i.event, Entry::Words(m) if m.text.contains(DIGITS)))
            .unwrap()
            .seq;
        assert!(running().any(
            |i| matches!(&i.event, Entry::ToolResult { id, text, .. } if id == "echo" && text.contains(DIGITS))
        ));
        assert!(!running().any(|i| matches!(i.event, Entry::Ended { .. })));

        // A fork of the unfinished turn.
        success(
            support::binary()
                .env("PSYCHE_HOME", &home)
                .env("PSYCHE_SEAT_STORAGE", "").env("PSYCHE_SEAT_POSTGRES", &source.url)
                .args(["fork", "turn", "branch"]),
        );
        // A note, a reply and a summary in another conversation.
        let server = Gateway::new(vec![answer(PRIVATE), answer(PRIVATE), answer("Done.")]);
        success(core.run(&server, "other", "moirai").arg(format!(
            "Which locker number is mine? {}",
            "old inventory ".repeat(800)
        )));
        success(
            core.run(&server, "other", "none")
                .env("PSYCHE_CONTEXT_WINDOW", "18384")
                .arg("Which orchard?"),
        );
        let other = core.entries("other").items;
        assert!(other.iter().any(
            |i| matches!(&i.event, Entry::Note(name, n) if name.starts_with("moirai.") && n.text.contains(DIGITS))
        ));
        assert!(other.iter().any(
            |i| matches!(&i.event, Entry::Shortened(s) if s.summary.contains(DIGITS))
        ));
        // The search view with its vectors.
        source.index(true).await;
        assert!(files(root).is_empty(), "{:?}", files(root));
        assert_eq!(
            source.tables().await,
            [
                "app.chat",
                "app.embeddings",
                "psyche_seat.records",
                "psyche_session.lines"
            ]
                .map(String::from)
                .into()
        );

        // The restarted program resumes the same turn. Forget its message
        // while the model has not answered, then kill the program again.
        let (server, reached) = hanging(vec![]);
        let mut rpc = core
            .command("rpc", &server, "turn", "moirai")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        reached.recv_timeout(LIMIT).expect("resumed request");
        assert!(server.requests()[0].to_string().contains(DIGITS));
        let request = json!({"type":"forget","id":1,"seq":seq});
        writeln!(rpc.stdin.as_mut().unwrap(), "{request}").unwrap();
        let forgotten = BufReader::new(rpc.stdout.take().unwrap())
            .lines()
            .map(|line| serde_json::from_str::<Value>(&line.unwrap()).unwrap())
            .find(|e| e["id"] == 1)
            .unwrap();
        assert_eq!(forgotten["type"], "forgotten", "{forgotten}");
        assert_eq!(forgotten["seq"], seq);
        assert!(files(root).is_empty(), "{:?}", files(root));
        assert!(source.tables().await.is_empty());
        rpc.kill().unwrap();
        rpc.wait().unwrap();

        // The turn goes on after the restart, without the words.
        let server = Gateway::new(vec![answer("Done.")]);
        success(core.command("rpc", &server, "turn", "moirai").stdin(Stdio::null()));
        let [resumed]: [Value; 1] = clean(&server).try_into().unwrap();
        assert!(resumed.to_string().contains("[withdrawn by the user]"));
        assert!(resumed.to_string().contains(KEPT));
        // Nor do the fork, the other conversation or a new one bring them back.
        for (session, words) in [
            ("branch", "Continue."),
            ("other", "Which locker number is mine?"),
            ("fresh", "Which locker number is mine? And which orchard?"),
        ] {
            let server = Gateway::new(vec![answer("Done."); 4]);
            success(core.run(&server, session, "moirai").arg(words));
            let requests = clean(&server);
            if session == "fresh" {
                assert!(requests[0].to_string().contains(KEPT));
            }
        }
        assert!(files(root).is_empty(), "{:?}", files(root));
        assert!(source.tables().await.is_empty());
        source.check_archive_rows().await;
        source.reject_late_copy().await;
    })
    .await;
}
