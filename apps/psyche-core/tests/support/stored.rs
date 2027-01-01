// SPDX-License-Identifier: AGPL-3.0-only
//! The conversations of a folder that keeps them in PostgreSQL.
use psys_session_journal::Sessions;
use psys_session_journal_pg::PgJournals;
use std::path::Path;

/// Open them as a second program would. `folder` holds the marker of the seat.
pub fn sessions(url: &str, folder: &Path) -> Sessions {
    let marker = std::fs::read(folder.join("engines.postgres")).unwrap();
    let [id, _token]: [String; 2] = serde_json::from_slice(&marker).unwrap();
    let journals = PgJournals::open(url.parse().unwrap(), &id, folder, None).unwrap();
    journals.sessions()
}
