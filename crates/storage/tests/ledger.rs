// SPDX-License-Identifier: MIT
mod common;
use common::Temp;
use psyche_storage::recovery::{Error, Ledger};
use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering},
};

#[test]
fn uncertain_deliveries_are_not_retried_even_after_reopen() {
    let dir = Temp::new();
    let log = Ledger::create(&dir.0).unwrap();
    let sent = AtomicUsize::new(0);
    let send = || {
        sent.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    log.dispatch("mail-7", send).unwrap();
    assert!(
        log.dispatch::<()>("mail-8", || Err(std::io::Error::other("no reply")))
            .is_err()
    );
    let mark = log.checkpoint().unwrap();
    let reopened = Ledger::open(&dir.0, mark).unwrap();
    for key in ["mail-7", "mail-8"] {
        assert!(matches!(
            reopened.dispatch(key, send),
            Err(Error::AlreadyStarted)
        ));
    }
    assert_eq!(sent.load(Ordering::SeqCst), 1);
}

#[test]
fn missing_wrong_truncated_and_rolled_back_ledger_fail_closed() {
    let dir = Temp::new();
    let other = Temp::new();
    let log = Ledger::create(&dir.0).unwrap();
    let path = dir.0.join("recovery.log");
    let old = fs::read(&path).unwrap();
    let id = log.id().to_string();
    log.withdraw(&id, "seat A", "word\nquote").unwrap();
    let mark = log.checkpoint().unwrap();
    let mut torn = fs::read(&path).unwrap();
    let another = Ledger::create(&other.0).unwrap();
    assert!(another.withdraw(&id, "seat A", "word").is_err());
    assert!(Ledger::open(&other.0, mark).is_err());
    assert!(Ledger::create(&dir.0).is_err());
    fs::write(&path, old).unwrap();
    assert!(log.pending_review().is_err());
    assert!(Ledger::open(&dir.0, mark).is_err());
    torn.pop();
    fs::write(&path, torn).unwrap();
    assert!(Ledger::open(&dir.0, mark).is_err());
    fs::remove_file(&path).unwrap();
    assert!(
        log.dispatch::<()>("blocked", || panic!("sent with missing ledger"))
            .is_err()
    );
}
