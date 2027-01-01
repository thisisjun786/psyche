// SPDX-License-Identifier: AGPL-3.0-only
//! The shared contract of every place for journals, over files.
#![cfg(unix)]
#[path = "support/store.rs"]
mod store;
use psys_session_journal::Sessions;
use std::{fs, path::Path};

/// The contents of every file below this folder.
fn contents(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(contents(&path));
        } else {
            found.push(String::from_utf8_lossy(&fs::read(path).unwrap()).into_owned());
        }
    }
    found
}

#[tokio::test]
async fn files_keep_the_contract_of_every_store() {
    let [story, late, clear, purge] = [(); 4].map(|()| tempfile::tempdir().unwrap());
    store::story(&Sessions::at(story.path())).await;
    store::a_late_writer_is_refused(&Sessions::at(late.path())).await;
    store::clearing(&Sessions::at(clear.path()), |words| {
        contents(clear.path())
            .iter()
            .any(|text| text.contains(words))
    })
    .await;
    assert!(
        !contents(clear.path())
            .iter()
            .any(|text| text.contains("%PDF"))
    );
    store::withdrawing(&Sessions::at(purge.path()), || {
        let all = contents(purge.path());
        all.iter().filter(|text| text.starts_with("%PDF")).count()
    })
    .await;
}
