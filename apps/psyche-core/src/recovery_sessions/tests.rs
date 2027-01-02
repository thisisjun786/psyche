// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::{hands, index, live::talks::opening};
use psys_kit::exclusions::Exclusions;
use psys_session_journal::Session;
use psys_types::{Delivery, Entry, Message, MessageId, RunId, SessionKey};

const SEAT: &str = "3cc885ea-4596-4a82-a462-8ecddf9bf2a3";
const TOKEN: &str = "25fc80ec-4437-492d-b48e-0392df6ed62b";

fn journals() -> [(String, String); 1] {
    [(SEAT.into(), TOKEN.into())]
}

async fn record(db: &psys_session_journal::Sessions, key: &SessionKey, text: &str) -> String {
    let mut writer = Session::open(
        key.clone(),
        RunId(1),
        &hands::gate(),
        db.create(key).unwrap(),
    )
    .await
    .unwrap();
    let items = writer
        .record_batch(vec![
            opening(key),
            Entry::Words(Message {
                id: MessageId(1),
                delivery: Delivery::Immediate,
                text: text.into(),
                files: vec![],
                speaker: None,
            }),
            Entry::Placed(MessageId(1)),
            Entry::Ended {
                why: "done".into(),
                answer: None,
            },
        ])
        .await
        .unwrap();
    writer.line_source(&items[1], 0).id
}

fn bind(root: &Path) {
    fs::write(
        root.join("engines.postgres"),
        serde_json::to_vec(&[SEAT, TOKEN]).unwrap(),
    )
    .unwrap();
}

#[tokio::test]
async fn replay_matches_real_seat_and_line_ids_and_preserves_unrelated_history() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("sessions");
    let live = psys_session_journal::Sessions::at(&dir);
    let main = index::key("old/thread");
    let other = index::key("separate");
    let lost = record(&live, &main, "Forget the lilacs").await;
    let keep = record(&live, &other, "Remember the roses").await;
    let sessions = RecoverySessions::new(dir.clone());
    assert!(sessions.capture(false, &journals()).is_err());
    bind(&dir);
    fs::write(dir.join("gateway.json"), "never-archive").unwrap();
    let (bytes, lock) = sessions.capture(false, &journals()).unwrap();
    assert_eq!(sessions.bindings(&bytes).unwrap(), journals());
    assert!(
        !std::str::from_utf8(&bytes)
            .unwrap()
            .contains("never-archive")
    );
    // A backup and an open conversation leave each other alone. An update and a
    // restore do not.
    let writer = live.resume(&main).unwrap();
    assert!(sessions.capture(false, &journals()).is_ok());
    assert!(matches!(
        sessions.capture(true, &journals()),
        Err(Error::Busy)
    ));
    assert!(matches!(sessions.lock(), Err(Error::Busy)));
    drop((writer, lock));
    let (_, alone) = sessions.capture(true, &journals()).unwrap();
    assert!(live.resume(&main).is_err());
    drop(alone);
    let dest = root.path().join("restored");
    sessions
        .restore(
            Some(&bytes),
            &dest,
            &[(SEAT.into(), lost), ("another seat".into(), keep)],
            &[],
        )
        .unwrap();
    let restored = psys_session_journal::Sessions::at(&dest);
    assert_eq!(
        restored.history(&other).unwrap(),
        live.history(&other).unwrap()
    );
    assert!(restored.entries(&main).unwrap().withdrawn.contains(&2));
    assert!(
        restored
            .history(&main)
            .unwrap()
            .iter()
            .all(|i| !matches!(&i.event,Entry::Words(w) if w.text.contains("lilacs")))
    );
    assert!(!dest.join("gateway.json").exists());
}

#[test]
fn capture_and_replay_keep_only_the_latest_rule_names() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("sessions");
    let sessions = RecoverySessions::new(dir.clone());
    let (empty, lock) = sessions.capture(false, &[]).unwrap();
    assert!(sessions.bindings(&empty).unwrap().is_empty());
    drop(lock);
    fs::create_dir_all(&dir).unwrap();
    bind(&dir);
    let owner = index::owner();
    let rules = Exclusions::open(&dir, &owner, &[]).unwrap();
    rules
        .input("My room number is 4417, don't keep it.".into(), None, false)
        .unwrap();
    let (bytes, lock) = sessions.capture(false, &journals()).unwrap();
    assert!(!std::str::from_utf8(&bytes).unwrap().contains("4417"));
    let locker = || {
        let words = "My locker number is 5528, don't keep it.";
        rules.input(words.into(), None, false)
    };
    drop(lock);
    let (_, lock) = sessions.capture(true, &journals()).unwrap();
    assert!(locker().is_err());
    drop(lock);
    // While a conversation changes its rules, a backup waits and then gives up.
    let id = psys_kit::exclusions::owner_id(&owner);
    let changing = File::open(dir.join(format!("exclusions-{id}.lock"))).unwrap();
    changing.try_lock().unwrap();
    assert!(matches!(
        sessions.capture(false, &journals()),
        Err(Error::Busy)
    ));
    drop(changing);
    let first = root.path().join("first");
    sessions.restore(Some(&bytes), &first, &[], &[]).unwrap();
    let old = Exclusions::open(&first, &owner, &[]).unwrap();
    assert!(
        !old.summary("My room number is 9918.".into())
            .unwrap()
            .contains("9918")
    );
    let latest = root.path().join("latest");
    let id = psys_kit::exclusions::owner_id(&owner);
    sessions
        .restore(
            Some(&bytes),
            &latest,
            &[],
            &[
                (SEAT.into(), id.clone(), r#"["locker"]"#.into()),
                ("other".into(), id, "[]".into()),
            ],
        )
        .unwrap();
    let new = Exclusions::open(&latest, &owner, &[]).unwrap();
    assert!(
        !new.summary("My locker number is 5528.".into())
            .unwrap()
            .contains("5528")
    );
    assert!(
        new.summary("My room number is 9918.".into())
            .unwrap()
            .contains("9918")
    );
}

#[test]
fn a_folder_that_is_still_in_files_has_to_be_quiet_for_a_backup() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("sessions");
    fs::create_dir(&dir).unwrap();
    let open = File::open(&dir).unwrap();
    open.try_lock_shared().unwrap();
    let sessions = RecoverySessions::new(dir.clone());
    assert!(matches!(
        sessions.capture(false, &journals()),
        Err(Error::Busy)
    ));
    bind(&dir);
    assert!(sessions.capture(false, &journals()).is_ok());
}

#[test]
fn an_empty_set_predating_the_first_journal_keeps_later_exclusions() {
    let root = tempfile::tempdir().unwrap();
    let sessions = RecoverySessions::new(root.path().join("empty"));
    let (bytes, _lock) = sessions.capture(false, &[]).unwrap();
    let owner = index::owner();
    let id = exclusions::owner_id(&owner);
    let policies = [(SEAT.into(), id, r#"["locker"]"#.into())];
    for (name, part) in [("empty-set", Some(bytes.as_slice())), ("legacy-set", None)] {
        let dir = root.path().join(name);
        sessions.restore(part, &dir, &[], &policies).unwrap();
        assert!(!dir.join(seat::MARKER).exists());
        let rules = Exclusions::open(&dir, &owner, &[]).unwrap();
        assert!(
            !rules
                .summary("My locker number is 8532.".into())
                .unwrap()
                .contains("8532")
        );
        let (archived, _) = RecoverySessions::new(dir).capture(false, &[]).unwrap();
        assert!(
            Backup::parse(&archived)
                .unwrap()
                .rules
                .contains_key(&exclusions::owner_id(&owner))
        );
    }
}

#[test]
fn a_backup_waits_until_the_reports_of_everyone_are_in_the_database() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("sessions");
    fs::create_dir(&dir).unwrap();
    bind(&dir);
    let log = dir.join("reports-b/log.jsonl");
    fs::create_dir(log.parent().unwrap()).unwrap();
    fs::write(&log, "[]\n").unwrap();
    let sessions = RecoverySessions::new(dir);
    let cause = sessions
        .capture(false, &journals())
        .err()
        .unwrap()
        .to_string();
    assert!(cause.contains("promised reports"), "{cause}");
    fs::rename(&log, log.with_added_extension("imported")).unwrap();
    assert!(sessions.capture(false, &journals()).is_ok());
}

#[test]
fn missing_rules_and_links_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("sessions");
    fs::create_dir(&dir).unwrap();
    bind(&dir);
    let owner = index::owner();
    Exclusions::open(&dir, &owner, &[]).unwrap();
    let sessions = RecoverySessions::new(dir.clone());
    let kinds = dir
        .join(format!(
            "exclusions-{}",
            psys_kit::exclusions::owner_id(&owner)
        ))
        .join("kinds.json");
    fs::remove_file(&kinds).unwrap();
    assert!(sessions.capture(false, &journals()).is_err());
    let private = root.path().join("private");
    fs::write(&private, "[]").unwrap();
    std::os::unix::fs::symlink(private, kinds).unwrap();
    assert!(sessions.capture(false, &journals()).is_err());
}

#[tokio::test]
async fn interrupted_publication_is_closed_to_offline_and_live_readers() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("sessions");
    let live = psys_session_journal::Sessions::at(&dir);
    let key = index::key("pending");
    record(&live, &key, "private words").await;
    let marker = root.path().join(".psyche-restore-pending");
    fs::write(&marker, "pending").unwrap();
    assert!(index::list(&key.owner, &dir).is_err());
    assert!(index::receipts(&key.owner, &dir, &key.name).is_err());
    assert!(seat::select(&dir, None, &mut vec![]).await.is_err());
    fs::remove_file(&marker).unwrap();
    assert_eq!(index::list(&key.owner, &dir).unwrap().len(), 1);
    let seat = seat::select(&dir, None, &mut vec![]).await.unwrap();
    assert!(matches!(
        RecoverySessions::new(dir).lock(),
        Err(Error::Busy)
    ));
    drop(seat);
}

#[tokio::test]
#[ignore = "requires an isolated local PostgreSQL with database creation rights"]
async fn postgres_replays_later_forget_and_exclusion_from_the_tracked_ledger() {
    use psys_ledger_pg::PostgresSeat;
    use psys_storage::{
        large_files::LargeFiles,
        recovery::{Backups, Ledger, Plan},
    };
    use std::{env, process, sync::Arc};

    async fn connect(url: &str) -> tokio_postgres::Client {
        let (db, driver) = tokio_postgres::connect(url, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(driver);
        db
    }

    let url = env::var("PSYCHE_RECOVERY_TEST_URL").unwrap();
    // Give the real seat selection path its own environment without altering
    // other tests. Drop the disposable databases even on a failed assertion.
    let Some(root) = env::var_os("PSYCHE_SESSION_TEST_ROOT") else {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let admin = connect(&url).await;
        let names = ["live", "empty"].map(|label| format!("sessions_{label}_{}", process::id()));
        let mut child = process::Command::new(env::current_exe().unwrap());
        for (name, var) in names
            .iter()
            .zip(["SESSION_TEST_LIVE", "SESSION_TEST_EMPTY"])
        {
            admin
                .batch_execute(&format!("CREATE DATABASE {name}"))
                .await
                .unwrap();
            child.env(var, format!("{}/{name}", url.rsplit_once('/').unwrap().0));
        }
        let path = root.join("settings.json");
        fs::write(
            &path,
            serde_json::to_vec(
                &serde_json::json!({"ledger":root.join("ledger"), "state":root.join("state")}),
            )
            .unwrap(),
        )
        .unwrap();
        let status = child.env("PSYCHE_SESSION_TEST_ROOT", root)
            .env("PSYCHE_RECOVERY", path)
            .env("PSYCHE_HOME", root.join("home"))
            .env("ICARUS_API_KEY", "never-archive")
            .env_remove("PSYCHE_RECOVERY_DIR").env_remove("PSYCHE_RECOVERY_CHECKPOINT")
            .args(["--ignored", "--exact", "recovery_sessions::tests::postgres_replays_later_forget_and_exclusion_from_the_tracked_ledger"])
            .status().unwrap();
        for name in names {
            admin
                .batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)"))
                .await
                .unwrap();
        }
        assert!(status.success());
        return;
    };
    let root = PathBuf::from(root);
    let live = env::var("SESSION_TEST_LIVE").unwrap();
    let empty = env::var("SESSION_TEST_EMPTY").unwrap();
    for address in [&live, &empty] {
        PostgresSeat::prepare(address.parse().unwrap())
            .await
            .unwrap();
    }
    let mut source = connect(&live).await;
    let mut target = connect(&empty).await;
    let dir = root.join("sessions");
    for folder in ["state", "ledger", "backups"] {
        fs::create_dir(root.join(folder)).unwrap();
    }
    let ledger =
        Ledger::create_tracked(&root.join("ledger"), &root.join("state/checkpoint")).unwrap();
    ledger.enroll(&mut source).await.unwrap();
    for wrong in [None, Some(SEAT)] {
        assert!(
            PostgresSeat::open_journal_with_recovery(live.parse().unwrap(), None, wrong)
                .await
                .is_err()
        );
    }
    assert!(
        source
            .query_opt("SELECT FROM psyche_seat.journals", &[])
            .await
            .unwrap()
            .is_none()
    );
    let seat::Selected { seat, db, .. } =
        seat::select_for_chat(&dir, Some(live.as_ref()), &mut vec![])
            .await
            .unwrap();
    let key = index::key("source");
    let other = index::key("unrelated");
    let id = record(&db, &key, "later forgotten").await;
    record(&db, &other, "independent history").await;
    // The note points to an engine record, not directly to the user line.
    // The ledger contains only the root. The seat supplies the dependency.
    use psys_outlets::commit::{Claimed, Committed, Proposal, Step, StepKey};
    use psys_types::{At, Json, Note, Seen, SourceRef};
    seat.start("moirai").await.unwrap();
    let step = Step {
        engine: "moirai".into(),
        owner: key.owner.clone(),
        key: StepKey("keep".into()),
        basis: vec![],
        seen: None,
    };
    let Claimed::Yours(claim) = seat.claim(step, At(1), 100, 3).await.unwrap() else {
        panic!("missing claim")
    };
    let proposal = Proposal {
        kind: "memory".into(),
        at: At(1),
        body: Json("{}".into()),
        made_from: vec![SourceRef {
            id: id.clone(),
            revision: 1,
        }],
    };
    assert_eq!(
        seat.commit(claim, vec![proposal]).await.unwrap(),
        Committed::Written(vec![1])
    );
    let mut writer = Session::open(
        key.clone(),
        RunId(2),
        &hands::gate(),
        db.resume(&key).unwrap(),
    )
    .await
    .unwrap();
    let note = writer
        .record(Entry::Note(
            "recall".into(),
            Note {
                text: "private interpretation".into(),
                seen: Seen::Everyone,
                from: vec![SourceRef {
                    id: "record:1".into(),
                    revision: 1,
                }],
            },
        ))
        .await
        .unwrap();
    drop(writer);
    drop(seat);
    let plan = Plan::new(&[])
        .unwrap()
        .with_sessions(Arc::new(RecoverySessions::new(dir.clone())));
    let open = |ledger| {
        Backups::open(
            &root.join("backups"),
            plan.clone(),
            ledger,
            60.try_into().unwrap(),
            2.try_into().unwrap(),
        )
        .unwrap()
    };
    let mut sets = open(ledger);
    let files = LargeFiles::built_in(root.join("data"));
    db.set_title(&other, "independent title").unwrap();
    let archive = sets.run(&mut source, &files, true).await.unwrap().unwrap();
    drop(sets);
    let seat::Selected {
        seat,
        policy: policy_log,
        ..
    } = seat::select_for_chat(&dir, Some(live.as_ref()), &mut vec![])
        .await
        .unwrap();
    let policy = Exclusions::open_with_log(&dir, &key.owner, policy_log).unwrap();
    seat.withdraw_source(&id).await.unwrap();
    policy
        .input("My room number is 4417, don't keep it.".into(), None, false)
        .unwrap();
    // A release that reached disk but could not commit must not weaken
    // either an older set or a new capture before the next live open.
    let lock = File::open(root.join("ledger/recovery.log")).unwrap();
    lock.lock().unwrap();
    assert!(
        policy
            .input("You can keep my room number now.".into(), None, false)
            .is_err()
    );
    drop(lock);
    drop(seat);
    let owner = exclusions::owner_id(&key.owner);
    let (snapshot, guard) = RecoverySessions::new(dir.clone())
        .capture(false, &journals())
        .unwrap();
    assert_eq!(
        Backup::parse(&snapshot).unwrap().rules[&owner],
        r#"["room"]"#
    );
    drop(guard);
    let dest = root.join("restored");
    let reopened = seat::recovery(true).unwrap().unwrap();
    open(reopened)
        .restore(&mut target, &archive, &dest)
        .await
        .unwrap();
    let dir = dest.join("sessions");
    // A conversation comes back as it was at the backup. The seat still knows
    // that the source is withdrawn, so no engine builds on it again.
    let seat::Selected {
        seat, db: restored, ..
    } = seat::select_for_chat(&dir, Some(empty.as_ref()), &mut vec![])
        .await
        .unwrap();
    for key in [&key, &other] {
        assert_eq!(restored.history(key).unwrap(), db.history(key).unwrap());
    }
    assert!(
        restored
            .history(&key)
            .unwrap()
            .iter()
            .any(|i| i.seq == note.seq)
    );
    let sources = [&id, "record:1"].map(|id| SourceRef {
        id: id.to_owned(),
        revision: 1,
    });
    assert_eq!(seat.fallen(&sources).await.unwrap(), sources);
    drop(seat);
    assert_eq!(restored.list(&key.owner).unwrap().len(), 2);
    let policy = Exclusions::open(&dir, &key.owner, &[]).unwrap();
    assert!(
        !policy
            .summary("My room number is 1328.".into())
            .unwrap()
            .contains("1328")
    );
    seat::select(&dir, Some(empty.as_ref()), &mut vec![])
        .await
        .unwrap();
}

#[tokio::test]
async fn a_file_of_old_limits_neither_stops_a_backup_nor_comes_back() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("sessions");
    let live = psys_session_journal::Sessions::at(&dir);
    record(&live, &index::key("spent"), "first").await;
    bind(&dir);
    let old = format!("budget-{}.ledger", "a".repeat(64));
    fs::write(dir.join(&old), b"invalid or torn").unwrap();
    let sessions = RecoverySessions::new(dir.clone());
    let (bytes, guard) = sessions.capture(false, &journals()).unwrap();
    drop(guard);
    let mut set: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(set.get("budgets").is_none());
    // A set from before still holds them.
    set["budgets"] = serde_json::json!({&old: [
        {"Started":{"task":"Memory","at":1}},
        {"Receipt":{"task":"Memory","completion":"Completed",
            "charge":{"tokens":12,"cost_micros":3,"incomplete":false}}}]});
    for (name, bytes) in [("new", bytes), ("old", set.to_string().into_bytes())] {
        let dest = root.path().join(name);
        sessions.restore(Some(&bytes), &dest, &[], &[]).unwrap();
        assert!(!dest.join(&old).exists());
    }
}

/// Conversations of scenario steps, which the same database keeps.
#[test]
fn every_folder_of_the_database_is_in_one_set_and_returns_to_its_place() {
    let other = (
        "5d2c6a10-7a0e-4c38-8f5a-2a8f0e1b7c11".to_owned(),
        "9b1f4c0e-3c77-4b57-9a4e-6c1d2f3a4b5c".to_owned(),
    );
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("sessions");
    let steps = Path::new("sessions").join("scenarios-core").join("steps");
    fs::create_dir_all(root.path().join(&steps)).unwrap();
    bind(&dir);
    let marker = serde_json::to_vec(&other).unwrap();
    fs::write(root.path().join(&steps).join("engines.postgres"), marker).unwrap();
    let both = [journals()[0].clone(), other.clone()];
    let sessions = RecoverySessions::new(dir);

    let (bytes, held) = sessions.capture(false, &both).unwrap();
    assert_eq!(sessions.bindings(&bytes).unwrap(), both);
    drop(held);
    let dest = tempfile::tempdir().unwrap();
    let restored = dest.path().join("sessions");
    sessions.restore(Some(&bytes), &restored, &[], &[]).unwrap();
    let back = seat::binding(&dest.path().join(&steps).join("engines.postgres"));
    let back = back.unwrap().unwrap();
    assert_eq!((back.id, back.token), other);

    // A folder that another database serves is no part of this set.
    let (bytes, _held) = sessions.capture(false, &journals()).unwrap();
    assert_eq!(sessions.bindings(&bytes).unwrap(), journals());

    // No set writes outside the folder that it is restored to.
    for at in ["../away", "/away", "sessions/../../away", "sessions"] {
        let set = serde_json::json!({"binding":both[0],"journals":[],"rules":{},"database":true,
            "beside":[{"at":at,"folder":{"binding":other,"journals":[],"rules":{}}}]});
        assert!(
            sessions.bindings(set.to_string().as_bytes()).is_err(),
            "{at}"
        );
    }
}
