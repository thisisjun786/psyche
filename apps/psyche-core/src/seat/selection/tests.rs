// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::seat::kinds::propose;
use psys_outlets::commit::{Committed, Refusal};
use std::{env, os::unix::ffi::OsStrExt};

fn missing_socket(dir: &Path) -> String {
    format!("host={}", dir.join("absent").display())
}

async fn refused(dir: &Path, value: Option<&OsStr>) -> String {
    select(dir, value, &mut vec![])
        .await
        .err()
        .expect("unexpectedly opened engine storage")
        .1
}

#[tokio::test]
async fn invalid_setting_never_opens_a_file_or_echoes_the_value() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("sessions");
    for value in [
        OsStr::new(""),
        OsStr::new("invalid-marker"),
        OsStr::from_bytes(b"\xff"),
    ] {
        assert_eq!(refused(&dir, Some(value)).await, INVALID);
        assert!(!dir.exists());
    }
    let socket = missing_socket(&dir);
    let err = refused(&dir, Some(socket.as_ref())).await;
    assert!(err.contains("engine storage") && !err.contains(&socket));
    assert!(!dir.join("engines.json").exists());
    assert!(!dir.join(MARKER).exists());
}

#[tokio::test]
async fn password_length_never_affects_diagnostics_or_full_setting_mask() {
    let temp = tempfile::tempdir().unwrap();
    for length in [1, 3, 7, 8, 9] {
        let password = "Z".repeat(length);
        let gateway = crate::config::Gateway {
            base_url: "endpoint".into(),
            api_key: password.clone(),
        };
        let setting = format!("{} password={password}", missing_socket(temp.path()));
        let mut hidden = vec![];
        let Err(error) = select(temp.path(), Some(setting.as_ref()), &mut hidden).await else {
            panic!("opened an absent socket")
        };
        assert!(error.1.contains("engine storage"));
        assert!(!error.1.contains(&password));
        assert!(hidden.contains(&setting));
        assert_eq!(hidden.contains(&password), length >= 8);
        assert_eq!(
            hidden.contains(&password),
            gateway.into_hidden().contains(&password)
        );
    }
    // A complete socket setting can itself be shorter than the threshold.
    FileSeat::open(temp.path().join("engines.json"))
        .unwrap()
        .withdraw("outside")
        .unwrap();
    let short = format!("host={}", "/");
    let mut hidden = vec![];
    let result = select(temp.path(), Some(short.as_ref()), &mut hidden).await;
    assert!(result.is_err());
    assert!(hidden.contains(&short));
}

#[tokio::test]
async fn short_password_preserves_words_in_journal_and_request() {
    use psys_session_journal::{Session, Sessions};
    use psys_types::{
        Block, ChildGrant, Delivery, Entry, Format, Lane, Limits, Message, MessageId, Opening,
        RunId,
    };

    let temp = tempfile::tempdir().unwrap();
    let words = "The dev box runs the next experiment.";
    let setting = format!("{} password={}", missing_socket(temp.path()), &words[4..7]);
    let mut hidden = vec![];
    let result = select(temp.path(), Some(setting.as_ref()), &mut hidden).await;
    assert!(result.is_err());
    let key = crate::index::key("ordinary");
    let db = Sessions::at(temp.path());
    let gate = crate::hands::gate();
    let mut session = Session::open(key.clone(), RunId(1), &gate, db.create(&key).unwrap())
        .await
        .unwrap();
    let opening = Opening {
        affinity: key.clone(),
        format: Format::Responses,
        model: "test".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 100,
        lane: Lane("test".into()),
        fixed: String::new(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        grant: ChildGrant {
            tools: vec![],
            folder: "/work".into(),
            limits: Limits {
                turns: 2,
                retries: 1,
                deaths: 1,
                all_deaths: 1,
                ms: 1000,
            },
        },
        parent: None,
    };
    session
        .record_batch(vec![
            Entry::Opened(Box::new(opening)),
            Entry::Words(Message {
                id: MessageId(1),
                delivery: Delivery::Immediate,
                text: words.into(),
                files: vec![],
                speaker: None,
            }),
            Entry::Placed(MessageId(1)),
        ])
        .await
        .unwrap();
    drop(session);
    let items = db.entries(&key).unwrap().items;
    assert!(matches!(&items[1].event, Entry::Words(m) if m.text == words));
    let (_, request, _) = psys_outlets::replay::replay(&key, &items).unwrap();
    assert_eq!(request.messages[0].blocks, [Block::Text(words.into())]);
}

#[tokio::test]
async fn default_shares_file_and_excludes_switch_until_last_drop() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let socket = missing_socket(dir);
    let first = select(dir, None, &mut vec![]).await.unwrap();
    let second = select(dir, None, &mut vec![]).await.unwrap();
    drop(first);
    let pg = Some(OsStr::new(&socket));
    assert!(refused(dir, pg).await.contains("in use"));
    assert_eq!(
        propose(second.as_ref(), "world", &["task"]).await,
        Committed::Refused(Refusal::NotAllowed)
    );
    drop(second);
    // A server that does not answer leaves the folder as it was.
    let file = dir.join("engines.json");
    let before = fs::read(&file).unwrap();
    assert!(refused(dir, pg).await.contains("engine storage"));
    assert_eq!(fs::read(file).unwrap(), before);
    assert!(!dir.join(MARKER).exists());
}

fn local_database() -> String {
    ["host", "user", "dbname", "port"]
        .into_iter()
        .zip(["PGHOST", "PGUSER", "PGDATABASE", "PGPORT"])
        .map(|(key, var)| format!("{key}={}", env::var(var).expect(var)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A seat with something in every field: records from records, a withdrawal that
/// took two of them, a step without a result, a halted engine and a live claim.
async fn lived_in(path: &Path) -> FileSeat {
    use psys_outlets::{
        commit::{Claimed, Commit, Proposal, Step, StepKey},
        seat::{Disposition, DriverSeat},
    };
    use psys_types::{At, Json, Owner, SourceRef};
    let seat = FileSeat::open(path).unwrap();
    let owner = Owner::new("desk", "지우", "core").unwrap();
    let source = |id: &str, revision| SourceRef {
        id: id.into(),
        revision,
    };
    let steps = [
        (
            "moirai",
            "one",
            vec![source("line:1", 1)],
            Disposition::Answer,
        ),
        (
            "moirai",
            "two",
            vec![source("record:1", 1)],
            Disposition::Ready,
        ),
        (
            "pieria",
            "rule",
            vec![source("line:2", u64::MAX)],
            Disposition::Ready,
        ),
        ("pieria", "none", vec![], Disposition::Ready),
        ("world", "a", vec![], Disposition::GiveUp),
        ("world", "b", vec![], Disposition::GiveUp),
        ("world", "c", vec![], Disposition::GiveUp),
        (
            "moirai",
            "held",
            vec![source("line:2", u64::MAX)],
            Disposition::Ready,
        ),
    ];
    for (engine, key, basis, end) in steps {
        seat.start(engine).await.unwrap();
        let step = Step {
            engine: engine.into(),
            owner: owner.clone(),
            key: StepKey(key.into()),
            basis: basis.clone(),
            seen: (key == "two").then_some(1),
        };
        let claimed = seat.claim(step, At(5), 100, 3).await.unwrap();
        let Claimed::Yours(claim) = claimed else {
            panic!("{key}: {claimed:?}");
        };
        let body = Json(format!("{{\"text\":\"{key} \\u0000 말\"}}"));
        let written = match key {
            "held" => continue,
            "none" => vec![],
            _ => vec![Proposal {
                kind: "memory".into(),
                at: At(u64::MAX),
                body,
                made_from: basis,
            }],
        };
        let done = seat.finish_step(claim, written, end).await.unwrap();
        assert!(matches!(done, Committed::Written(_)), "{key}: {done:?}");
    }
    seat.stop("pieria").await.unwrap();
    seat.withdraw("line:1").unwrap();
    seat
}

#[tokio::test]
#[ignore = "requires an isolated local PostgreSQL test database"]
async fn a_folder_of_files_moves_whole_however_often_it_is_interrupted() {
    use psys_backend::{
        Restored,
        store::{Change, RowError, SharedStore, Store},
    };
    use psys_ledger_pg::backend::PgStore;
    let setting = local_database();
    let value = Some(OsStr::new(&setting));
    let (config, _) = local_config(&setting).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let path = dir.join("engines.json");
    let file = lived_in(&path).await;
    // Other files of the folder are nobody's business here.
    fs::create_dir(dir.join("goals")).unwrap();
    fs::write(dir.join("goals/board.json"), "{}").unwrap();

    // Two people were promised something, and only one of them comes back.
    let people = ["reports-a", "reports-b"];
    let row = |expect, body: &str| Change {
        key: "clock/schedule/one".into(),
        expect,
        body: Some(body.into()),
    };
    for name in people {
        let reports = SharedStore::at(dir.join(name));
        reports.commit(vec![row(0, "early")]).await.unwrap();
        reports.commit(vec![row(1, name)]).await.unwrap();
    }

    // Stopped after the records are saved and before the folder is bound. The
    // file still counts, so a session on files can go on with it.
    let begun = open_journal(&config, None, None).await.unwrap();
    let journal = begun.journal().unwrap().clone();
    stage(dir, &journal).unwrap();
    let moved = moving::engines(dir, &begun).await.unwrap();
    assert_eq!(moved, Some(6));
    assert_eq!(begun.contents().await.unwrap(), file.contents().unwrap());
    drop(begun);
    drop(select(dir, None, &mut vec![]).await.unwrap());
    file.withdraw("line:2").unwrap();
    let contents = file.contents().unwrap();
    let original = fs::read(&path).unwrap();

    // The next start takes the same seat and leaves nothing twice.
    let look = async |id: &str| {
        let token = binding(&dir.join(MARKER)).unwrap().unwrap().token;
        let journal = Journal {
            id: id.into(),
            token,
        };
        let seat = open_journal(&config, Some(journal), None).await.unwrap();
        seat.contents().await.unwrap()
    };
    let selected = select_for_chat(dir, value, &mut vec![]).await.unwrap();
    assert_eq!(binding(&dir.join(MARKER)).unwrap().unwrap().id, journal.id);
    assert_eq!(look(&journal.id).await, contents);
    assert!(!path.exists());
    let kept = dir.join("engines.json.imported.2");
    assert_eq!(fs::read(&kept).unwrap(), original);
    for name in people {
        let store = format!("{}/{name}", journal.id);
        let store = PgStore::open_as(config.clone(), &store, &Restored, None).await;
        let store = store.unwrap();
        // Whoever read it before its last change in the file is still too late.
        let late = store.commit(vec![row(1, "late")]).await;
        assert_eq!(late, Err(RowError::Conflict));
        let saved = store.get("clock/schedule/one").await.unwrap().unwrap();
        assert_eq!((saved.version, saved.body.as_str()), (2, name));
        assert!(dir.join(name).join("log.jsonl.imported").exists());
    }
    assert!(book::waiting(dir).unwrap().is_empty());
    // What fell stays fallen, and a later step gets the next number.
    let fallen = selected.seat.fallen_since(0, 9).await.unwrap();
    assert_eq!(fallen.len(), 5, "{fallen:?}");
    let next = propose(selected.seat.as_ref(), "moirai", &["memory"]).await;
    assert_eq!(next, Committed::Written(vec![contents.last + 1]));
    drop(selected);

    // Stopped after the folder was bound and before the file was put away. The
    // records written since then stay.
    let later = look(&journal.id).await;
    fs::hard_link(&kept, &path).unwrap();
    drop(select(dir, value, &mut vec![]).await.unwrap());
    assert!(!path.exists() && kept.exists());
    assert_eq!(look(&journal.id).await, later);

    // A file that never belonged to the move is left alone and not read.
    fs::write(&path, &original[..original.len() - 1]).unwrap();
    drop(select(dir, value, &mut vec![]).await.unwrap());
    assert_eq!(fs::read(&path).unwrap(), original[..original.len() - 1]);
    assert_eq!(look(&journal.id).await, later);
    assert!(dir.join("goals/board.json").exists());
}

#[tokio::test]
#[ignore = "requires an isolated local PostgreSQL test database"]
async fn records_that_postgres_cannot_hold_leave_the_folder_in_its_file() {
    use psys_types::SourceRef;
    let setting = local_database();
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let path = dir.join("engines.json");
    let file = lived_in(&path).await;
    file.put(&SourceRef {
        id: "a\0b".into(),
        revision: 1,
    })
    .unwrap();
    let before = fs::read(&path).unwrap();
    let cause = refused(dir, Some(setting.as_ref())).await;
    assert!(cause.contains("their file is unchanged"), "{cause}");
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(!dir.join(MARKER).exists());
    assert!(!dir.join("engines.json.imported").exists());
    drop(select(dir, None, &mut vec![]).await.unwrap());
}

#[tokio::test]
#[ignore = "requires an isolated local PostgreSQL test database"]
async fn starts_at_the_same_time_bind_a_folder_once() {
    let setting = local_database();
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let contents = lived_in(&dir.join("engines.json"))
        .await
        .contents()
        .unwrap();
    let start = || async {
        let mut hidden = vec![];
        select(dir, Some(setting.as_ref()), &mut hidden).await
    };
    let (one, two, three) = tokio::join!(start(), start(), start());
    for seat in [one, two, three] {
        let fallen = seat.unwrap().fallen_since(0, 9).await.unwrap();
        assert_eq!(fallen.len(), 3);
    }
    let (config, _) = local_config(&setting).unwrap();
    let bound = binding(&dir.join(MARKER)).unwrap();
    let seat = open_journal(&config, bound, None).await.unwrap();
    assert_eq!(seat.contents().await.unwrap(), contents);
}

#[tokio::test]
async fn a_binding_or_damaged_marker_prevents_fallback() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    publish(
        dir,
        &Journal {
            id: "a".into(),
            token: "b".into(),
        },
    )
    .unwrap();
    assert!(refused(dir, None).await.contains("PSYCHE_SEAT_POSTGRES"));
    fs::write(dir.join(MARKER), b"{").unwrap();
    assert!(refused(dir, None).await.contains("engine storage"));
    assert!(!dir.join("engines.json").exists());
}

#[tokio::test]
#[ignore = "requires an isolated local PostgreSQL test database"]
async fn local_journal_identity_and_kind_policy() {
    let setting = local_database();
    let value = Some(OsStr::new(&setting));
    let temp = tempfile::tempdir().unwrap();
    let a = temp.path().join("first");
    let b = temp.path().join("second");
    let moved = temp.path().join("renamed");
    let mut hidden = vec![];
    let first = select_for_chat(&a, value, &mut hidden).await.ok().unwrap();
    // This session may never use the recall index, so another one still can.
    assert!(first.index.is_some());
    let gate = fs::File::open(a.join("engines.backend.lock")).unwrap();
    gate.try_lock_shared().unwrap();
    drop(gate);
    let seat = first.seat;
    assert!(hidden.contains(&setting));
    assert!(
        !fs::read_to_string(a.join(MARKER))
            .unwrap()
            .contains(&setting)
    );
    assert_eq!(
        propose(seat.as_ref(), "world", &["task"]).await,
        Committed::Refused(Refusal::NotAllowed)
    );
    assert_eq!(
        propose(seat.as_ref(), "moirai", &["memory"]).await,
        Committed::Written(vec![1])
    );
    drop(seat);
    fs::rename(&a, &moved).unwrap();
    let original = binding(&moved.join(MARKER)).unwrap().unwrap();
    let seat = select(&moved, value, &mut vec![]).await.unwrap();
    let owner = crate::index::owner();
    assert_eq!(seat.read("moirai", &owner, 0, 2).await.unwrap().len(), 1);
    let other = select(&b, value, &mut vec![]).await.unwrap();
    assert!(other.read("moirai", &owner, 0, 2).await.unwrap().is_empty());
    let second = binding(&b.join(MARKER)).unwrap().unwrap();
    assert!(original.id != second.id && original.token != second.token);
    publish(
        &b,
        &Journal {
            id: original.id,
            token: second.token,
        },
    )
    .unwrap();
    assert!(refused(&b, value).await.contains("engine storage"));
    assert!(!b.join("engines.json").exists());
}

#[tokio::test]
async fn host_completion_survives_reopening_the_selected_store() {
    use crate::{completion::Step, live::App};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let app = App::default();
    let records = app.work_records(dir).await.unwrap();
    let mut work = records
        .create("estimate", dir, vec![Step::value("cost", "42")])
        .await
        .unwrap();
    let done = work.check(|_| panic!("nothing to send")).await.unwrap();
    assert!(done.complete());
    drop(work);
    drop(records);
    let reopened = app.work_records(dir).await.unwrap();
    let work = reopened.open("estimate", dir).await.unwrap();
    assert_eq!(work.history().await.unwrap(), [done]);
    let seat = select(dir, None, &mut vec![]).await.unwrap();
    assert_eq!(
        propose(seat.as_ref(), "world", &["completed"]).await,
        Committed::Refused(Refusal::NotAllowed)
    );
}

#[test]
fn an_interrupted_rule_change_follows_the_recovery_ledger() {
    use psys_kit::exclusions::{Exclusions, PREVIOUS, owner_id};
    let root = tempfile::tempdir().unwrap();
    let owner = crate::index::owner();
    let folder = root.path().join(format!("exclusions-{}", owner_id(&owner)));
    let log: Arc<dyn RuleLog> = Arc::new(PolicyLog {
        ledger: Ledger::create(root.path()).unwrap(),
        seat: "seat".into(),
    });
    let open = || Exclusions::open_with_log(root.path(), &owner, Some(log.clone()));
    let user = open().unwrap();
    user.input("Don't keep my room number.".into(), None, false)
        .unwrap();
    let lock = fs::File::open(root.path().join("recovery.log")).unwrap();
    lock.lock().unwrap();
    let release = "You can keep my room number now.";
    assert!(user.input(release.into(), None, false).is_err());
    assert!(folder.join(PREVIOUS).exists());
    assert!(open().is_err());
    drop(lock);
    // The release never reached the ledger, so the rule still stands.
    let user = open().unwrap();
    assert!(!folder.join(PREVIOUS).exists());
    assert!(!user.summary("Room 4417".into()).unwrap().contains("4417"));
}
