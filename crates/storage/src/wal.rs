// SPDX-License-Identifier: AGPL-3.0-only
//! PostgreSQL writes every change to its write-ahead log (WAL) first, so text
//! that a withdrawal removed stays there for a while. See "What forgetting
//! leaves behind" in the README.
use tokio_postgres::Client;

/// Ask for a checkpoint, so that PostgreSQL no longer needs the older log for
/// crash recovery and can remove or reuse it. A role without `pg_checkpoint` is
/// refused and nothing else changes. Never switches or removes log files.
///
/// Call it after the withdrawal has committed, outside any transaction. The
/// withdrawal is complete either way, so there is no result to act on.
pub async fn nudge(db: &Client) {
    let _ = db.batch_execute("CHECKPOINT").await;
}
