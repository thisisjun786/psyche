// SPDX-License-Identifier: AGPL-3.0-only
use psys::completion::{Dispatch, Part, Receipt, Records, Step};
use psys_outlets::commit::{Claimed, Commit, Committed, Proposal, RecordReader, StepKey};
use psys_runtime::drive::seat::FileSeat;
use psys_types::{At, Json, Owner, SourceRef};
use std::{fs, sync::Arc};

fn steps() -> Vec<Step> {
    vec![
        Step::value("date", "Monday"),
        Step::value("room", "B12"),
        Step {
            id: "notice".into(),
            requires: vec!["date".into()],
            parts: vec![Part::Text("Meet on ".into()), Part::Use("date".into())],
            send_to: Some("desk".into()),
        },
        Step {
            id: "copy".into(),
            requires: vec!["notice".into()],
            parts: vec![Part::Use("notice".into())],
            send_to: None,
        },
    ]
}

fn owner() -> Owner {
    Owner::new("shop", "local", "porter").unwrap()
}

fn delivered(dispatch: &Dispatch) -> Option<Receipt> {
    Some(Receipt {
        dispatch: dispatch.clone(),
        confirmation: "post-office-123".into(),
    })
}

#[tokio::test]
async fn files_must_still_match_and_only_the_right_receipt_proves_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let seat = FileSeat::open(dir.path().join("ledger")).unwrap();
    let records = Records::new(Arc::new(seat), owner());
    let mut work = records
        .create("meeting", dir.path(), steps())
        .await
        .unwrap();
    let notice = work.path("notice").unwrap();
    let bytes = fs::read(&notice).unwrap();
    assert_eq!(bytes, b"Meet on Monday");
    fs::remove_file(&notice).unwrap();
    assert!(work.check(delivered).await.is_err());
    fs::write(&notice, b"Meet on Sunday").unwrap();
    assert!(work.check(delivered).await.is_err());
    fs::write(&notice, bytes).unwrap();
    let mut queries = 0;
    let created = work
        .check(|_| {
            queries += 1;
            None
        })
        .await
        .unwrap();
    assert_eq!(queries, 1);
    assert_eq!(created.pending[0].destination, "desk");
    assert!(!created.complete());
    let wrong = work
        .check(|dispatch| {
            let mut receipt = delivered(dispatch)?;
            receipt.dispatch.revision += 1;
            Some(receipt)
        })
        .await
        .unwrap();
    assert!(!wrong.complete());
    assert!(work.check(delivered).await.unwrap().complete());
}

#[tokio::test]
async fn passing_the_date_and_even_repeating_its_text_is_not_consumption() {
    let dir = tempfile::tempdir().unwrap();
    let seat = FileSeat::open(dir.path().join("ledger")).unwrap();
    let records = Records::new(Arc::new(seat), owner());
    let mut plan = steps();
    plan[2].parts = vec![Part::Text("Meet on Monday".into())];
    let mut work = records.create("meeting", dir.path(), plan).await.unwrap();
    let report = work.check(delivered).await.unwrap();
    assert_eq!(report.unused, [("notice".into(), "date".into())]);
    assert!(!report.complete());
}

#[tokio::test]
async fn correction_preserves_history_and_only_reissues_consumers() {
    let dir = tempfile::tempdir().unwrap();
    let seat = FileSeat::open(dir.path().join("ledger")).unwrap();
    let records = Records::new(Arc::new(seat), owner());
    let mut work = records
        .create("meeting", dir.path(), steps())
        .await
        .unwrap();
    let mut first_receipt = None;
    let original = work
        .check(|dispatch| {
            first_receipt = delivered(dispatch);
            first_receipt.clone()
        })
        .await
        .unwrap();
    assert!(original.complete());
    let room = work.path("room").unwrap();
    let old = work.path("copy").unwrap();
    drop(work);
    let mut work = records.open("meeting", dir.path()).await.unwrap();
    let changed = work
        .correct("date", "Friday", "venue moved the event")
        .await
        .unwrap();
    assert_eq!(changed, ["date", "notice", "copy"]);
    assert_eq!(room, work.path("room").unwrap());
    assert_eq!(fs::read(&old).unwrap(), b"Meet on Monday");
    assert_eq!(
        fs::read(work.path("copy").unwrap()).unwrap(),
        b"Meet on Friday"
    );
    let pending = work.check(|_| first_receipt.clone()).await.unwrap();
    assert!(!pending.complete());
    let updated = work.check(delivered).await.unwrap();
    assert!(updated.complete());
    assert_eq!(updated.reason.as_deref(), Some("venue moved the event"));
    assert_eq!(work.history().await.unwrap(), [original, updated]);
}

#[tokio::test]
async fn corrections_reuse_unrelated_receipts_and_reject_a_stale_writer() {
    let dir = tempfile::tempdir().unwrap();
    let seat = Arc::new(FileSeat::open(dir.path().join("ledger")).unwrap());
    let records = Records::new(seat.clone(), owner());
    let mut plan = steps();
    plan[1].send_to = Some("staff".into());
    let mut work = records.create("meeting", dir.path(), plan).await.unwrap();
    assert!(work.correct("date", "Friday", "early").await.is_err());
    let first = work.check(delivered).await.unwrap();
    let mut stale = records.open("meeting", dir.path()).await.unwrap();
    assert!(work.correct("date", "Friday", " ").await.is_err());
    work.correct("date", "Friday", "postponed").await.unwrap();
    assert!(stale.correct("date", "Saturday", "stale").await.is_err());
    assert!(stale.check(delivered).await.is_err());
    let second = work
        .check(|dispatch| {
            assert_eq!(dispatch.step, "notice");
            delivered(dispatch)
        })
        .await
        .unwrap();
    assert!(second.complete());
    assert_eq!(first.receipts[0], second.receipts[0]);
    let other = Records::new(seat, Owner::new("other", "local", "porter").unwrap());
    assert!(other.open("meeting", dir.path()).await.is_err());
    assert_eq!(
        work.check(|_| panic!("already confirmed")).await.unwrap(),
        second
    );
    assert_eq!(work.history().await.unwrap(), [first, second]);
}

#[tokio::test]
async fn changing_an_output_during_lookup_leaves_no_completion_record() {
    let dir = tempfile::tempdir().unwrap();
    let seat = Arc::new(FileSeat::open(dir.path().join("ledger")).unwrap());
    let records = Records::new(seat, owner());
    let mut work = records
        .create("meeting", dir.path(), steps())
        .await
        .unwrap();
    let file = work.path("copy").unwrap();
    let result = work
        .check(|dispatch| {
            fs::write(&file, "replaced").unwrap();
            delivered(dispatch)
        })
        .await;
    assert!(result.is_err());
    assert!(work.history().await.unwrap().is_empty());
}

#[tokio::test]
async fn an_unrelated_file_is_not_needed_to_issue_a_correction_but_still_required_to_finish() {
    let dir = tempfile::tempdir().unwrap();
    let seat = Arc::new(FileSeat::open(dir.path().join("ledger")).unwrap());
    let records = Records::new(seat, owner());
    let mut work = records
        .create("meeting", dir.path(), steps())
        .await
        .unwrap();
    let original = work.check(delivered).await.unwrap();
    let room = work.path("room").unwrap();
    fs::remove_file(&room).unwrap();
    work.correct("date", "Friday", "postponed").await.unwrap();
    assert!(!room.exists());
    assert!(work.check(delivered).await.is_err());
    assert_eq!(work.history().await.unwrap(), [original]);
    fs::write(&room, "B12").unwrap();
    assert!(work.check(delivered).await.unwrap().complete());
}

#[tokio::test]
async fn reopening_cannot_split_an_edition_between_output_directories() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let seat = Arc::new(FileSeat::open(dir.path().join("ledger")).unwrap());
    let records = Records::new(seat, owner());
    let mut work = records
        .create("meeting", dir.path(), steps())
        .await
        .unwrap();
    work.check(delivered).await.unwrap();
    assert!(records.open("meeting", elsewhere.path()).await.is_err());
    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn expired_claims_do_not_permanently_block_an_explicit_host_check() {
    use psys_outlets::commit::{Claimed, Commit, Step as ClaimStep, StepKey};
    use psys_types::{At, SourceRef};
    let dir = tempfile::tempdir().unwrap();
    let seat = Arc::new(FileSeat::open(dir.path().join("ledger")).unwrap());
    let records = Records::new(seat.clone(), owner());
    let mut work = records
        .create("meeting", dir.path(), steps())
        .await
        .unwrap();
    let step = ClaimStep {
        engine: "completion".into(),
        owner: owner(),
        key: StepKey("meeting/completed/1".into()),
        basis: vec![SourceRef {
            id: "record:1".into(),
            revision: 1,
        }],
        seen: None,
    };
    for now in [1, 3, 5] {
        assert!(matches!(
            seat.claim(step.clone(), At(now), 1, 3).await.unwrap(),
            Claimed::Yours(_)
        ));
    }
    // The exhausted attempt is closed without recording success. A new
    // explicit request can proceed, including after restarting the host.
    assert!(work.check(delivered).await.is_err());
    assert!(work.history().await.unwrap().is_empty());
    let records_so_far = seat.read("completion", &owner(), 0, 10).await.unwrap();
    assert_eq!(records_so_far[1].proposal.kind, "give_up");
    let mut work = records.open("meeting", dir.path()).await.unwrap();
    assert!(work.check(delivered).await.unwrap().complete());
    assert_eq!(work.history().await.unwrap().len(), 1);
}

#[tokio::test]
async fn replacing_the_directory_with_a_copy_during_lookup_does_not_complete_work() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original");
    let path = dir.path().join("out");
    fs::create_dir(&path).unwrap();
    let seat = Arc::new(FileSeat::open(dir.path().join("ledger")).unwrap());
    let records = Records::new(seat, owner());
    let mut work = records.create("meeting", &path, steps()).await.unwrap();
    let result = work
        .check(|dispatch| {
            fs::rename(&path, &original).unwrap();
            fs::create_dir(&path).unwrap();
            for file in fs::read_dir(&original).unwrap() {
                let file = file.unwrap();
                fs::copy(file.path(), path.join(file.file_name())).unwrap();
            }
            delivered(dispatch)
        })
        .await;
    assert!(result.is_err());
    fs::remove_dir_all(&path).unwrap();
    fs::rename(&original, &path).unwrap();
    assert!(work.history().await.unwrap().is_empty());
}

#[tokio::test]
async fn an_id_that_an_earlier_version_planned_under_keeps_its_one_meaning() {
    let dir = tempfile::tempdir().unwrap();
    let seat = Arc::new(FileSeat::open(dir.path().join("ledger")).unwrap());
    seat.start("completion").await.unwrap();
    let mut last = None;
    for (kind, key) in [
        ("plan", "report/edition/1"),
        ("artifact", "report/artifact/1"),
    ] {
        let basis: Vec<SourceRef> = last.take().into_iter().collect();
        let step = psys_outlets::commit::Step {
            engine: "completion".into(),
            owner: owner(),
            key: StepKey(key.into()),
            basis: basis.clone(),
            seen: None,
        };
        let Claimed::Yours(claim) = seat.claim(step, At(1), 1, 3).await.unwrap() else {
            panic!("not claimed")
        };
        let row = Proposal {
            kind: kind.into(),
            at: At(1),
            made_from: basis,
            body: Json("{}".into()),
        };
        let Committed::Written(seqs) = seat.commit(claim, vec![row]).await.unwrap() else {
            panic!("not written")
        };
        last = Some(SourceRef {
            id: format!("record:{}", seqs[0]),
            revision: 1,
        });
    }
    let records = Records::new(seat, owner());
    let opened = records.open("report", dir.path()).await;
    assert_eq!(opened.err(), Some("work not found"));
    let created = records.create("report", dir.path(), steps()).await;
    assert_eq!(created.err(), Some("work already recorded"));
    let other = records.create("notes", dir.path(), steps()).await;
    assert!(other.is_ok());
}
