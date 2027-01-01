// SPDX-License-Identifier: AGPL-3.0-only
use psys_contract::handoff::{Attachment, Blob, Code, Notes, Parcel, ParcelLimits, Refusal};

fn file(name: &str, size: u64) -> Attachment {
    Attachment {
        name: name.into(),
        blob: Blob {
            sha256: "ab".repeat(32),
            size,
        },
        executable: false,
    }
}

fn parcel() -> Parcel {
    Parcel {
        job: "fix-login".into(),
        notes: Notes {
            next_action: "run the tests".into(),
            ..Notes::default()
        },
        code: Some(Code {
            bundle: file("x", 10).blob,
            branch: Some("feat/login".into()),
            head: "12".repeat(20),
            uncommitted: None,
            shallow: vec![],
            large: vec![],
        }),
        files: vec![file("models/a.bin", 20)],
        session: vec![file("journal.jsonl", 5)],
    }
}

fn refused(change: impl FnOnce(&mut Parcel)) -> Refusal {
    let mut parcel = parcel();
    change(&mut parcel);
    parcel.check(&ParcelLimits::default()).unwrap_err()
}

#[test]
fn an_ordinary_parcel_survives_the_wire() {
    let parcel = parcel();
    parcel.check(&ParcelLimits::default()).unwrap();
    let text = serde_json::to_string(&parcel).unwrap();
    assert_eq!(serde_json::from_str::<Parcel>(&text).unwrap(), parcel);
    assert_eq!(parcel.blobs().map(|b| b.size).sum::<u64>(), 35);
}

#[test]
fn no_name_leaves_its_folder() {
    for name in [
        "../up",
        "/etc/passwd",
        "a/../../b",
        "a//b",
        ".",
        "",
        "C:/x",
        "a\\b",
        ".git/config",
        "sub/.GIT/hooks/pre-commit",
    ] {
        assert_eq!(
            refused(|p| p.files[0].name = name.into()),
            Refusal::Invalid("file name"),
            "{name}"
        );
        assert_eq!(
            refused(|p| p.session[0].name = name.into()),
            Refusal::Invalid("session file"),
            "{name}"
        );
    }
    let twice = |p: &mut Parcel| p.files.push(file("Models/A.bin", 1));
    assert_eq!(refused(twice), Refusal::Invalid("file name"));
}

#[test]
fn malformed_hashes_commits_branches_and_notes_are_refused() {
    let code = |f: fn(&mut Code)| refused(move |p| f(p.code.as_mut().unwrap()));
    assert_eq!(code(|c| c.head = "HEAD".into()), Refusal::Invalid("commit"));
    assert_eq!(
        code(|c| c.uncommitted = Some("--all".into())),
        Refusal::Invalid("commit")
    );
    assert_eq!(
        code(|c| c.branch = Some("--force".into())),
        Refusal::Invalid("branch")
    );
    assert_eq!(
        refused(|p| p.files[0].blob.sha256 = "../../x".into()),
        Refusal::Invalid("sha256")
    );
    assert_eq!(refused(|p| p.job = " ".into()), Refusal::Invalid("job"));
    assert_eq!(
        refused(|p| p.notes.changed_files = vec!["../x".into()]),
        Refusal::Invalid("changed file")
    );
}

#[test]
fn limits_count_every_byte_and_file() {
    let limits = |files, file_bytes, total_bytes| ParcelLimits {
        files,
        file_bytes,
        total_bytes,
    };
    let parcel = parcel();
    assert_eq!(parcel.check(&limits(2, 20, 35)), Ok(()));
    for tight in [limits(1, 20, 35), limits(2, 19, 35), limits(2, 20, 34)] {
        assert_eq!(parcel.check(&tight), Err(Refusal::ParcelTooLarge));
    }
    let mut endless = parcel;
    endless.files[0].blob.size = u64::MAX;
    let open = limits(9, u64::MAX, u64::MAX - 1);
    assert_eq!(endless.check(&open), Err(Refusal::ParcelTooLarge));
}
