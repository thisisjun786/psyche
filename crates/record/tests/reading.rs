// SPDX-License-Identifier: AGPL-3.0-only
//! `cargo test --release -p psys-session-journal --test reading -- --ignored --nocapture`
#![cfg(unix)]
#[path = "support/reading.rs"]
mod reading;
#[allow(dead_code, reason = "every place for journals shares these")]
#[path = "support/store.rs"]
mod store;
use psys_session_journal::Sessions;
use std::{
    fs,
    time::{Duration, SystemTime},
};

#[tokio::test]
#[ignore = "a measurement, run it alone in a release build"]
async fn one_conversation_beside_many_files() {
    let root = tempfile::tempdir_in(".").unwrap();
    let settle = || {
        let old = SystemTime::now() - Duration::from_secs(60);
        for owner in fs::read_dir(root.path()).unwrap() {
            for file in fs::read_dir(owner.unwrap().path()).unwrap() {
                let path = file.unwrap().path();
                if path.extension().is_some_and(|kind| kind == "jsonl") {
                    let file = fs::File::options().append(true).open(path).unwrap();
                    file.set_modified(old).unwrap();
                }
            }
        }
    };
    let fresh = || Sessions::at(root.path());
    reading::measure("files", &fresh(), settle, fresh).await;
}
