// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::{sync::mpsc, time::Duration};

// Leave accepted, placed words with no answer or outstanding tools.
fn pending(root: &Path, engines: &str) {
    let (sent, request) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let limit = Duration::from_secs(15);
    let gateway = Gateway::routed(1, move |_| {
        sent.send(()).unwrap();
        wait.recv_timeout(limit).unwrap();
        None
    });
    let mut app = run(root, &gateway, "source")
        .args(["--engines", engines, "Review the orchard"])
        .spawn()
        .unwrap();
    let arrived = request.recv_timeout(limit);
    app.kill().unwrap();
    app.wait().unwrap();
    arrived.unwrap();
    release.send(()).unwrap();
}

#[tokio::test]
async fn delegated_task_leaves_new_village_news_for_the_person() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let prepared = tempfile::tempdir_in(root).unwrap();
    fs::write(
        root.join("cradle.json"),
        morning(prepared.path()).await.to_string(),
    )
    .unwrap();
    // Publish the morning snapshot after the person's words have been
    // placed but before the model asks for a delegated task.
    let mut morning = Some(prepared.path().join("sessions/engines.json"));
    let seat = root.join("sessions/engines.json");
    let delegate = response(json!({
        "type":"function_call","call_id":"review","name":"delegate",
        "arguments":json!({"name":"critic","task":"Review the fruit","tools":[]}).to_string()
    }));
    let gateway = Gateway::observed(vec![delegate, answer(), answer()], move |_| {
        if let Some(snapshot) = morning.take() {
            let lock = fs::File::open(seat.with_added_extension("lock")).unwrap();
            lock.lock().unwrap();
            fs::rename(snapshot, &seat).unwrap();
        }
        true
    });
    finish(
        run(root, &gateway, "source").args(["--engines", "cradle", "--allow", "delegate"]),
        "Continue",
    );
    let db = Sessions::at(root.join("sessions"));
    let child = db
        .entries(&key("source"))
        .unwrap()
        .items
        .into_iter()
        .find_map(|item| match item.event {
            Entry::ChildStarted(start) => Some(start.child),
            _ => None,
        })
        .expect("delegated session");
    let child_notes = notes(root, &child.name);
    work(root, "source", "cradle");
    let person = notes(root, "source");
    assert!(
        child_notes.is_empty(),
        "child: {child_notes:?}, parent: {person:?}"
    );
    let requests = gateway.requests();
    let task = requests
        .iter()
        .find(|r| r["tools"].as_array().is_none_or(Vec::is_empty))
        .unwrap();
    assert!(!task.to_string().contains("Map the garden."));
    assert!(person.iter().any(
        |(name, note)| name == "cradle.heard" && note.text.contains("Dropped: Map the garden.")
    ));
}

fn village_command(
    root: &Path,
    gateway: &Gateway,
    world: &str,
    args: &[&str],
) -> std::process::Output {
    support::binary()
        .current_dir(root.join("work"))
        .env("PSYCHE_HOME", root)
        .env("PSYCHE_PRODUCT", companion(root))
        .env("PSYCHE_ENGINES", "cradle")
        .env("PSYCHE_WORLD", world)
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "local")
        .args(args)
        .output()
        .unwrap()
}

#[tokio::test]
async fn an_interrupted_run_still_requires_cradle_in_a_fork() {
    for resident in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut file = morning(root).await;
        if !resident {
            file["cast"][0]["id"] = json!("visitor");
            file["seeds"] = json!([]);
        }
        fs::write(root.join("cradle.json"), file.to_string()).unwrap();
        pending(root, "cradle");
        let gateway = Gateway::new(vec![answer()]);
        let command = |world: &str, args: &[&str]| village_command(root, &gateway, world, args);
        let db = Sessions::at(root.join("sessions"));
        let branch = key("branch");
        assert!(
            command("off", &["fork", "source", "branch"])
                .status
                .success()
        );
        for name in ["source", "branch"] {
            assert_eq!(db.unfinished_world_exchange(&key(name)).unwrap(), resident);
            let stopped = command("off", &["resume", name]);
            assert!(!stopped.status.success(), "{name} resumed without Clotho");
            assert!(String::from_utf8_lossy(&stopped.stderr).contains("Clotho"));
        }
        assert!(gateway.requests().is_empty());
        let resumed = command("on", &["resume", "branch"]);
        assert!(resumed.status.success(), "{resumed:?}");
        assert!(command("off", &["fork", "branch", "copy"]).status.success());
        let visits = db.world_exchanges(&branch.owner).unwrap();
        assert_eq!(visits.len(), usize::from(resident));
        if resident {
            assert!(visits[0].0.contains(r#""name":"branch""#));
        }
    }
}

async fn before_arrival(
    root: &Path,
) -> psys_session_journal::Session<psys_session_journal::SessionStore> {
    let db = Sessions::at(root.join("sessions"));
    let source = key("source");
    let first = Gateway::new(vec![answer()]);
    finish(
        run(root, &first, "source").args(["--engines", "none"]),
        "First",
    );
    // Leave only the next run's dependency, as a crash before accepting words would.
    struct Deny;
    impl psys_permission::Rules for Deny {
        fn may(&self, _: &SessionKey, _: &psys_types::Call, _: bool) -> Option<bool> {
            Some(false)
        }
    }
    let file = db.resume(&source).unwrap();
    let mut session = psys_session_journal::Session::open(
        source.clone(),
        psys_types::RunId(2),
        &psys_permission::Gate::new(Box::new(Deny)),
        file,
    )
    .await
    .unwrap();
    session.note("requires Cradle").await.unwrap();
    session
}

#[tokio::test]
async fn a_legacy_fork_keeps_the_dependency_without_creating_a_visit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut session = before_arrival(root).await;
    // Before arrival metadata, the dependency was a separate note.
    session
        .record(Entry::Words(psys_types::Message {
            id: psys_types::MessageId(session.read().len() as u64 + 1),
            delivery: psys_types::Delivery::Immediate,
            text: "Review the orchard".into(),
            files: vec![],
            speaker: None,
        }))
        .await
        .unwrap();
    drop(session);
    let gateway = Gateway::new(vec![answer()]);
    let command = |args: &[&str]| village_command(root, &gateway, "off", args);
    let db = Sessions::at(root.join("sessions"));
    assert!(command(&["fork", "source", "branch"]).status.success());
    for name in ["source", "branch"] {
        assert!(!db.unfinished_world_exchange(&key(name)).unwrap());
        let output = command(&["resume", name]);
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("Clotho"),
            "{output:?}"
        );
    }
    assert!(gateway.requests().is_empty());
}

#[tokio::test]
async fn a_stale_dependency_cannot_block_a_second_restart_with_world_off() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let db = Sessions::at(root.join("sessions"));
    let source = key("source");
    drop(before_arrival(root).await);
    assert!(!db.unfinished_exchange(&source).unwrap());
    pending(root, "none");
    assert!(db.unfinished_exchange(&source).unwrap());
    let gateway = Gateway::new(vec![answer()]);
    let output = village_command(root, &gateway, "off", &["resume", "source"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(db.ended_exchanges(&source.owner).unwrap().len(), 2);
    assert!(db.world_exchanges(&source.owner).unwrap().is_empty());
}

#[test]
fn resumed_fork_ends_an_exchange_without_new_words() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    pending(root, "none");
    let gateway = Gateway::new(vec![answer()]);
    let command = |args: &[&str]| {
        let output = support::binary()
            .current_dir(root.join("work"))
            .env("PSYCHE_HOME", root)
            .env("PSYCHE_PRODUCT", companion(root))
            .env("PSYCHE_ENGINES", "none")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "local")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    command(&["fork", "source", "branch"]);
    command(&["resume", "branch"]);
    let db = Sessions::at(root.join("sessions"));
    let branch = key("branch");
    let entries = db.entries(&branch).unwrap();
    let cut = entries.origins.last().unwrap().0;
    let words = entries
        .items
        .iter()
        .find(|i| matches!(i.event, Entry::Words(_)))
        .unwrap();
    assert!(words.seq <= cut);
    assert!(
        !entries
            .items
            .iter()
            .any(|i| i.seq > cut && matches!(i.event, Entry::Words(_)))
    );
    let end = entries
        .items
        .iter()
        .find(|i| matches!(i.event, Entry::Ended { .. }))
        .unwrap();
    assert!(end.seq > cut && end.run == words.run);
    command(&["fork", "branch", "finished"]);
    let ended = db.ended_exchanges(&branch.owner).unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].1, end.at);
    assert!(ended[0].0.contains("\"name\":\"branch\""));
}
