// SPDX-License-Identifier: AGPL-3.0-only
//! Originals of conversations that are files, without and with a library.
#[path = "support/library.rs"]
mod library;
use psys_session_journal::Sessions;

#[tokio::test]
async fn a_large_original_moves_in_pieces_beside_the_journals_as_well() {
    let root = tempfile::tempdir().unwrap();
    library::beside(&Sessions::at(root.path()), root.path()).await;
}

#[tokio::test]
async fn the_library_takes_new_originals_and_the_journals_decide_which_stay() {
    let root = tempfile::tempdir().unwrap();
    library::deciding(&Sessions::at(root.path()), root.path()).await;
}
