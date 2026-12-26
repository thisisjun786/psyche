// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;
use crate::seat::kinds::propose;
use psyche_outlets::commit::{Committed, Refusal};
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
    let file = dir.join("engines.json");
    let before = fs::read(&file).unwrap();
    assert!(refused(dir, pg).await.contains("new sessions folder"));
    assert_eq!(fs::read(file).unwrap(), before);
    assert!(!dir.join(MARKER).exists());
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
    let setting = ["host", "user", "dbname", "port"]
        .into_iter()
        .zip(["PGHOST", "PGUSER", "PGDATABASE", "PGPORT"])
        .map(|(key, var)| format!("{key}={}", env::var(var).expect(var)))
        .collect::<Vec<_>>()
        .join(" ");
    let value = Some(OsStr::new(&setting));
    let temp = tempfile::tempdir().unwrap();
    let a = temp.path().join("first");
    let b = temp.path().join("second");
    let moved = temp.path().join("renamed");
    let mut hidden = vec![];
    let seat = select(&a, value, &mut hidden).await.unwrap();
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
