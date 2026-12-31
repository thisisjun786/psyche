// SPDX-License-Identifier: AGPL-3.0-only
//! Psyche's own PostgreSQL schema. Every table starts here, and the crates that
//! use the tables run these migrations. Products add theirs with [`crate::products`].
use std::fmt;
use tokio_postgres::Transaction;

/// Records, sources, memories and the product registry, in order. Append only.
/// Installations keep the number of each one they ran.
const SEAT: [&str; 7] = [
    include_str!("../migrations/seat/001.sql"),
    include_str!("../migrations/seat/002.sql"),
    include_str!("../migrations/seat/003.sql"),
    include_str!("../migrations/seat/004.sql"),
    include_str!("../migrations/seat/005.sql"),
    include_str!("../migrations/seat/006.sql"),
    include_str!("../migrations/seat/007_memory.sql"),
];

/// The ledger of a hub and its workers. Append only. It has a history of its
/// own, because a product can use it without a seat.
const FLEET: [&str; 1] = [include_str!("../migrations/fleet/001.sql")];

/// Withdraw source `$2` of seat `$1` with everything made from it. The caller
/// holds the seat row. Returns how many sources this call withdrew.
pub const WITHDRAW: &str = include_str!("../migrations/withdraw.sql");

/// Split `@text@` into search terms the same way for the index and a query.
pub const MEMORY_TERMS: &str = include_str!("../migrations/memory_terms.sql");

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("newer PostgreSQL seat schema version {0}, supported through {last}", last = SEAT.len())]
    Newer(i32),
    #[error("incomplete PostgreSQL seat migration history")]
    Incomplete,
    #[error("the PostgreSQL fleet schema is newer than this version or incomplete")]
    Fleet,
    #[error("embedding dimension differs from existing view")]
    Dimensions,
    #[error(transparent)]
    Database(#[from] tokio_postgres::Error),
}

/// The versions an up-to-date installation has run.
pub fn versions() -> Vec<i32> {
    (1..).take(SEAT.len()).collect()
}

/// Bring a new or existing database up to this version. Concurrent callers wait
/// for each other. Nothing changes until the caller commits.
pub async fn install(tx: &Transaction<'_>) -> Result<(), Error> {
    tx.batch_execute("SELECT pg_advisory_xact_lock(1886615909, 1936023924)")
        .await?;
    tx.batch_execute(
        "CREATE SCHEMA IF NOT EXISTS psyche_seat;
         CREATE TABLE IF NOT EXISTS psyche_seat.migrations (version integer PRIMARY KEY)",
    )
    .await?;
    let done = tx
        .query(
            "SELECT version FROM psyche_seat.migrations ORDER BY version",
            &[],
        )
        .await?;
    let known = versions();
    for (index, row) in done.iter().enumerate() {
        let version: i32 = row.get(0);
        if !known.contains(&version) && version > 0 {
            return Err(Error::Newer(version));
        }
        if known.get(index) != Some(&version) {
            return Err(Error::Incomplete);
        }
    }
    for (version, sql) in known.iter().zip(SEAT).skip(done.len()) {
        tx.batch_execute(sql).await?;
        tx.execute("INSERT INTO psyche_seat.migrations VALUES ($1)", &[version])
            .await?;
    }
    Ok(())
}

/// Bring the hub's ledger up to this version. Concurrent callers wait for each
/// other. Nothing changes until the caller commits.
pub async fn install_fleet(tx: &Transaction<'_>) -> Result<(), Error> {
    tx.batch_execute(
        "SELECT pg_advisory_xact_lock(1886615909, 1718379892);
         CREATE SCHEMA IF NOT EXISTS psyche_fleet;
         CREATE TABLE IF NOT EXISTS psyche_fleet.migrations (version integer PRIMARY KEY)",
    )
    .await?;
    let sql = "SELECT version FROM psyche_fleet.migrations ORDER BY version";
    let done = tx.query(sql, &[]).await?;
    let done: Vec<i32> = done.iter().map(|row| row.get(0)).collect();
    let steps: Vec<(i32, &str)> = (1..).zip(FLEET).collect();
    if done.len() > steps.len() || done.iter().zip(&steps).any(|(have, (n, _))| have != n) {
        return Err(Error::Fleet);
    }
    for (version, sql) in &steps[done.len()..] {
        tx.batch_execute(sql).await?;
        tx.execute(
            "INSERT INTO psyche_fleet.migrations VALUES ($1)",
            &[version],
        )
        .await?;
    }
    Ok(())
}

// Installations of the recall view kept no version numbers. Look for what each
// migration leaves behind.
struct Step {
    done: &'static str,
    sql: &'static str,
}

const LINEAGE: &str = "to_regprocedure('psyche_recall.restricted(text,boolean)') IS NOT NULL";
const RECALL: [Step; 11] = [
    Step {
        done: "to_regclass('psyche_recall.verdicts') IS NOT NULL",
        sql: include_str!("../migrations/recall/002.sql"),
    },
    Step {
        done: "to_regclass('psyche_recall.live_vectors') IS NOT NULL",
        sql: include_str!("../migrations/recall/003.sql"),
    },
    Step {
        done: "EXISTS(SELECT FROM pg_catalog.pg_attribute
            WHERE attrelid='psyche_recall.live_vectors'::regclass AND attname='known' AND NOT attisdropped)",
        sql: include_str!("../migrations/recall/004.sql"),
    },
    Step {
        done: "to_regprocedure('psyche_recall.erase_doc()') IS NOT NULL",
        sql: include_str!("../migrations/recall/005.sql"),
    },
    Step {
        done: "to_regclass('psyche_recall.relations') IS NOT NULL",
        sql: include_str!("../migrations/recall/006.sql"),
    },
    Step {
        done: "EXISTS(SELECT FROM pg_catalog.pg_constraint
            WHERE conrelid='psyche_recall.docs'::regclass AND conname='line_origin')",
        sql: include_str!("../migrations/recall/007.sql"),
    },
    Step {
        done: "EXISTS(SELECT FROM pg_catalog.pg_attribute
            WHERE attrelid='psyche_recall.relations'::regclass AND attname='fiction' AND NOT attisdropped)",
        sql: include_str!("../migrations/recall/008.sql"),
    },
    Step {
        done: "to_regclass('psyche_recall.missing_vectors') IS NOT NULL",
        sql: include_str!("../migrations/recall/009.sql"),
    },
    Step {
        done: LINEAGE,
        sql: include_str!("../migrations/recall/010_lineage_visibility.sql"),
    },
    Step {
        done: "EXISTS(SELECT FROM pg_catalog.pg_constraint
            WHERE conrelid='psyche_recall.docs'::regclass AND conname='searchable_document_kind')",
        sql: include_str!("../migrations/recall/011_authority_hypothesis.sql"),
    },
    Step {
        done: "to_regclass('psyche_recall.peer_entries') IS NOT NULL",
        sql: include_str!("../migrations/recall/012_peer_entries.sql"),
    },
];

/// The disposable recall view, ready for its engine.
pub struct Recall {
    /// The quoted schema that holds the `vector` extension.
    pub vector_schema: String,
    /// This call added lineage. The engine has to work out the order of the
    /// existing replacements again in the same transaction.
    pub reorder: bool,
}

async fn holds(tx: &Transaction<'_>, test: impl fmt::Display) -> Result<bool, Error> {
    Ok(tx.query_one(&*format!("SELECT {test}"), &[]).await?.get(0))
}

/// Install or upgrade the recall view. One database keeps one embedding width
/// from its first vector on.
pub async fn install_recall(tx: &Transaction<'_>, dims: i32) -> Result<Recall, Error> {
    tx.batch_execute(
        "SELECT pg_catalog.pg_advisory_xact_lock(733621904);
         SET LOCAL search_path = pg_catalog;
         CREATE EXTENSION IF NOT EXISTS vector WITH SCHEMA public;",
    )
    .await?;
    // Identifiers cannot be bound. PostgreSQL quotes the installed namespace.
    let vector_schema: String = tx
        .query_one(
            "SELECT pg_catalog.quote_ident(n.nspname)
             FROM pg_catalog.pg_extension e JOIN pg_catalog.pg_namespace n ON n.oid=e.extnamespace
             WHERE e.extname='vector'",
            &[],
        )
        .await?
        .get(0);
    let sql = |text: &str| text.replace("@vector@", &vector_schema);
    if !holds(tx, "to_regclass('psyche_recall.config') IS NOT NULL").await? {
        tx.batch_execute(&sql(include_str!("../migrations/recall/001.sql")))
            .await?;
        tx.execute(
            "INSERT INTO psyche_recall.config(dims) VALUES ($1)",
            &[&dims],
        )
        .await?;
    }
    let stored: i32 = tx
        .query_one("SELECT dims FROM psyche_recall.config", &[])
        .await?
        .get(0);
    let reorder = !holds(tx, LINEAGE).await?;
    for step in RECALL {
        if !holds(tx, step.done).await? {
            tx.batch_execute(&sql(step.sql)).await?;
        }
    }
    // An index without a single vector has not committed to a width yet.
    if dims != stored
        && tx
            .execute(
                "UPDATE psyche_recall.config SET dims=$1
                 WHERE NOT EXISTS (SELECT FROM psyche_recall.docs WHERE embedding IS NOT NULL)
                 AND NOT EXISTS (SELECT FROM psyche_recall.marks WHERE embedding_model IS NOT NULL)",
                &[&dims],
            )
            .await?
            != 1
    {
        return Err(Error::Dimensions);
    }
    Ok(Recall {
        vector_schema,
        reorder,
    })
}
