// SPDX-License-Identifier: AGPL-3.0-only
//! Psyche's own PostgreSQL schema. Every table starts here, and the crates that
//! use the tables run these migrations. Products add theirs with [`crate::products`].
use crate::pg::{holds, upgrade};
use tokio_postgres::Transaction;

/// Records, sources, memories and the product registry, in order. Append only.
/// Installations keep the number of each one they ran.
const SEAT: [&str; 8] = [
    include_str!("../migrations/seat/001.sql"),
    include_str!("../migrations/seat/002.sql"),
    include_str!("../migrations/seat/003.sql"),
    include_str!("../migrations/seat/004.sql"),
    include_str!("../migrations/seat/005.sql"),
    include_str!("../migrations/seat/006.sql"),
    include_str!("../migrations/seat/007_memory.sql"),
    include_str!("../migrations/seat/008_backend_records.sql"),
];

/// The ledger of a hub and its workers. Append only. It has a history of its
/// own, because a product can use it without a seat.
const FLEET: [&str; 1] = [include_str!("../migrations/fleet/001.sql")];

/// The records of a product's clock, deliveries and approvals. Append only.
pub(crate) const BACKEND: [&str; 2] = [
    include_str!("../migrations/backend/001.sql"),
    include_str!("../migrations/backend/002.sql"),
];

/// What is collected to teach models later. Append only. It names no table of
/// another schema, so an installation without it is complete.
pub(crate) const CORPUS: [&str; 2] = [
    include_str!("../migrations/corpus/001.sql"),
    include_str!("../migrations/corpus/002.sql"),
];
/// Held while the tables of the corpus are installed, and by an upgrade that found none.
pub(crate) const CORPUS_LOCK: &str = "SELECT pg_advisory_xact_lock(1886615909, 1668248176)";

/// The conversations. Append only. They have a history of their own, because an
/// installation keeps them here or as files.
pub(crate) const SESSION: [&str; 1] = [include_str!("../migrations/session/001.sql")];

/// Held while the tables of conversations are installed, and by an upgrade that found none.
pub(crate) const SESSION_LOCK: &str = "SELECT pg_advisory_xact_lock(1886615909, 1936028526)";

/// Who holds which large file. Append only.
pub(crate) const FILES: [&str; 1] = [include_str!("../migrations/files/001.sql")];

/// Held while those records are installed, and by an upgrade that found none.
pub(crate) const FILES_LOCK: &str = "SELECT pg_advisory_xact_lock(1886615909, 1718185075)";

/// Originals of what a device captured. Append only. An installation has them
/// only if its owner turned capture on.
pub(crate) const CAPTURE: [&str; 2] = [
    include_str!("../migrations/capture/001.sql"),
    include_str!("../migrations/capture/002.sql"),
];

/// Held while the tables of captures are installed, and by an upgrade that found none.
pub(crate) const CAPTURE_LOCK: &str = "SELECT pg_advisory_xact_lock(1886615909, 1667330164)";

/// The originals of messages that were read in. Append only. It has a history of its
/// own, because an installation can read nothing in.
pub(crate) const INGEST: [&str; 2] = [
    include_str!("../migrations/ingest/001.sql"),
    include_str!("../migrations/ingest/002.sql"),
];

/// Held while those tables are installed, and by an upgrade that found none.
pub(crate) const INGEST_LOCK: &str = "SELECT pg_advisory_xact_lock(1886615909, 1768842611)";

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
    #[error("newer or incomplete {0} schema, stop every engine and drop it to rebuild")]
    Projection(&'static str),
    #[error("no projection is registered for this engine")]
    Unknown,
    #[error("the PostgreSQL fleet schema is newer than this version or incomplete")]
    Fleet,
    #[error("the PostgreSQL backend schema is newer than this version or incomplete")]
    Backend,
    #[error("the PostgreSQL corpus schema is newer than this version or incomplete")]
    Corpus,
    #[error("the PostgreSQL session schema is newer than this version or incomplete")]
    Session,
    #[error("the PostgreSQL records of large files are newer than this version or incomplete")]
    Files,
    #[error("the PostgreSQL capture schema is newer than this version or incomplete")]
    Capture,
    #[error("the PostgreSQL ingest schema is newer than this version or incomplete")]
    Ingest,
    #[error("this login does not exist, or row security cannot hold it to one store")]
    Login,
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
    let current = upgrade(tx, "psyche_fleet", &FLEET).await?;
    current.then_some(()).ok_or(Error::Fleet)
}

/// Bring the records of the shared backend parts up to this version. Concurrent
/// callers wait for each other. Nothing changes until the caller commits.
pub async fn install_backend(tx: &Transaction<'_>) -> Result<(), Error> {
    tx.batch_execute(
        "SELECT pg_advisory_xact_lock(1886615909, 1650549605);
         CREATE SCHEMA IF NOT EXISTS psyche_backend;
         CREATE TABLE IF NOT EXISTS psyche_backend.migrations (version integer PRIMARY KEY)",
    )
    .await?;
    let current = upgrade(tx, "psyche_backend", &BACKEND).await?;
    current.then_some(()).ok_or(Error::Backend)
}

/// Bring the tables of the conversations up to this version. Concurrent callers
/// wait for each other. Nothing changes until the caller commits.
///
/// # Errors
/// Fails if a newer version made the tables or PostgreSQL refuses.
pub async fn install_session(tx: &Transaction<'_>) -> Result<(), Error> {
    tx.batch_execute(SESSION_LOCK).await?;
    tx.batch_execute(
        "CREATE SCHEMA IF NOT EXISTS psyche_session;
         CREATE TABLE IF NOT EXISTS psyche_session.migrations (version integer PRIMARY KEY)",
    )
    .await?;
    let current = upgrade(tx, "psyche_session", &SESSION).await?;
    current.then_some(()).ok_or(Error::Session)
}

/// Bring the records of large files up to this version. Concurrent callers wait
/// for each other. Nothing changes until the caller commits.
pub async fn install_files(tx: &Transaction<'_>) -> Result<(), Error> {
    tx.batch_execute(FILES_LOCK).await?;
    tx.batch_execute(
        "CREATE SCHEMA IF NOT EXISTS psyche_files;
         CREATE TABLE IF NOT EXISTS psyche_files.migrations (version integer PRIMARY KEY)",
    )
    .await?;
    let current = upgrade(tx, "psyche_files", &FILES).await?;
    current.then_some(()).ok_or(Error::Files)
}

/// Bring the originals of captures up to this version. Concurrent callers wait for
/// each other. Nothing changes until the caller commits.
///
/// # Errors
/// Fails if a newer version made the tables or PostgreSQL refuses.
pub async fn install_capture(tx: &Transaction<'_>) -> Result<(), Error> {
    tx.batch_execute(CAPTURE_LOCK).await?;
    tx.batch_execute(
        "CREATE SCHEMA IF NOT EXISTS psyche_capture;
         CREATE TABLE IF NOT EXISTS psyche_capture.migrations (version integer PRIMARY KEY)",
    )
    .await?;
    let current = upgrade(tx, "psyche_capture", &CAPTURE).await?;
    current.then_some(()).ok_or(Error::Capture)
}

/// Whether the backend tables are at this version, without changing anything. A
/// login that was granted a store can ask.
///
/// # Errors
/// Fails if a newer version made the tables or this login may not read them.
pub async fn backend_ready(db: &tokio_postgres::Client) -> Result<bool, Error> {
    // `to_regclass` refuses a login without rights on the schema. The catalog
    // answers anyone, so the refusal comes from the table itself.
    ready(db, "psyche_backend", BACKEND.len())
        .await?
        .ok_or(Error::Backend)
}

/// `None` if the history of `schema` is newer than `steps` or has a gap.
async fn ready(
    db: &tokio_postgres::Client,
    schema: &str,
    steps: usize,
) -> Result<Option<bool>, Error> {
    let exists = "SELECT EXISTS (SELECT FROM pg_catalog.pg_class c
        JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
        WHERE n.nspname=$1 AND c.relname='migrations')";
    if !db.query_one(exists, &[&schema]).await?.get::<_, bool>(0) {
        return Ok(Some(false));
    }
    let sql = format!("SELECT version FROM {schema}.migrations ORDER BY version");
    let rows = db.query(&*sql, &[]).await?;
    let done: Vec<i32> = rows.iter().map(|row| row.get(0)).collect();
    let known: Vec<i32> = (1..).take(steps).collect();
    Ok(known.starts_with(&done).then(|| done == known))
}

/// Bring the originals of read messages up to this version. Concurrent callers
/// wait for each other. Nothing changes until the caller commits.
///
/// # Errors
/// Fails if a newer version made the tables or PostgreSQL refuses.
pub async fn install_ingest(tx: &Transaction<'_>) -> Result<(), Error> {
    tx.batch_execute(INGEST_LOCK).await?;
    tx.batch_execute(
        "CREATE SCHEMA IF NOT EXISTS psyche_ingest;
         CREATE TABLE IF NOT EXISTS psyche_ingest.migrations (version integer PRIMARY KEY)",
    )
    .await?;
    let current = upgrade(tx, "psyche_ingest", &INGEST).await?;
    current.then_some(()).ok_or(Error::Ingest)
}

/// Whether the ingest tables are at this version, without changing anything. A
/// login that was granted the originals of a person can ask.
///
/// # Errors
/// Fails if a newer version made the tables or this login may not read them.
pub async fn ingest_ready(db: &tokio_postgres::Client) -> Result<bool, Error> {
    ready(db, "psyche_ingest", INGEST.len())
        .await?
        .ok_or(Error::Ingest)
}

/// Let an existing login use the read messages of `holder`, beside those of anyone
/// it was granted before, and of nobody else.
/// Repeat it on a restored database, since a backup grants no access.
///
/// # Errors
/// [`Error::Login`] for a login that does not exist or that row security cannot
/// hold: a superuser, one with `BYPASSRLS`, and the owner of the tables.
pub async fn grant_ingest(tx: &Transaction<'_>, holder: &str, role: &str) -> Result<(), Error> {
    let sql = "INSERT INTO psyche_ingest.access(principal,holder)
        SELECT r.oid,$2 FROM pg_catalog.pg_roles r
        JOIN pg_catalog.pg_class c ON c.oid='psyche_ingest.accounts'::regclass
        WHERE r.rolname=$1 AND NOT r.rolsuper AND NOT r.rolbypassrls
          AND NOT pg_has_role(r.oid,c.relowner,'USAGE')
        ON CONFLICT (principal,holder) DO UPDATE SET holder=excluded.holder
        RETURNING pg_catalog.quote_ident($1)";
    let row = tx.query_opt(sql, &[&role, &holder]).await?;
    let role: String = row.ok_or(Error::Login)?.get(0);
    tx.batch_execute(&format!(
        "GRANT USAGE ON SCHEMA psyche_ingest TO {role};
         GRANT SELECT ON psyche_ingest.migrations TO {role};
         GRANT SELECT, INSERT, UPDATE ON psyche_ingest.accounts, psyche_ingest.rooms TO {role};
         GRANT SELECT, INSERT, UPDATE, DELETE ON psyche_ingest.messages,
            psyche_ingest.versions, psyche_ingest.attachments TO {role}"
    ))
    .await?;
    Ok(())
}

/// Let an existing login use one store of the backend tables, and nothing else
/// in them. Repeat it on a restored database, since a backup grants no access.
///
/// # Errors
/// [`Error::Login`] for a login that does not exist or that row security cannot
/// hold: a superuser, one with `BYPASSRLS`, and the owner of the tables.
pub async fn grant_backend(tx: &Transaction<'_>, store: &str, role: &str) -> Result<(), Error> {
    let sql = "INSERT INTO psyche_backend.access(principal,store)
        SELECT oid,$2 FROM pg_catalog.pg_roles
        WHERE rolname=$1 AND NOT rolsuper AND NOT rolbypassrls AND NOT psyche_backend.owns(rolname)
        ON CONFLICT (principal,store) DO UPDATE SET store=excluded.store
        RETURNING pg_catalog.quote_ident($1)";
    let row = tx.query_opt(sql, &[&role, &store]).await?;
    let role: String = row.ok_or(Error::Login)?.get(0);
    tx.batch_execute(&format!(
        "GRANT USAGE ON SCHEMA psyche_backend TO {role};
         GRANT SELECT ON psyche_backend.migrations TO {role};
         GRANT SELECT, INSERT, UPDATE, DELETE ON psyche_backend.rows TO {role};
         GRANT SELECT, INSERT ON psyche_backend.links TO {role};
         GRANT SELECT, DELETE ON psyche_backend.restored TO {role}"
    ))
    .await?;
    Ok(())
}

/// Bring the tables of collected training data up to this version. Concurrent
/// callers wait for each other. Nothing changes until the caller commits.
///
/// # Errors
/// [`Error::Corpus`] if a newer version made the tables.
pub async fn install_corpus(tx: &Transaction<'_>) -> Result<(), Error> {
    tx.batch_execute(CORPUS_LOCK).await?;
    tx.batch_execute(
        "CREATE SCHEMA IF NOT EXISTS psyche_corpus;
         CREATE TABLE IF NOT EXISTS psyche_corpus.migrations (version integer PRIMARY KEY)",
    )
    .await?;
    let current = upgrade(tx, "psyche_corpus", &CORPUS).await?;
    current.then_some(()).ok_or(Error::Corpus)
}

/// Let an existing login add to the corpus. It cannot read back what it or
/// anybody else added, only how far a stream was recorded. Repeat it on a
/// restored database, since a backup grants no access.
///
/// # Errors
/// [`Error::Login`] for a login that does not exist or that row security cannot
/// hold: a superuser, one with `BYPASSRLS`, and the owner of the tables.
pub async fn grant_corpus(tx: &Transaction<'_>, role: &str) -> Result<(), Error> {
    let sql = "SELECT pg_catalog.quote_ident(r.rolname) FROM pg_catalog.pg_roles r
        WHERE r.rolname=$1 AND NOT r.rolsuper AND NOT r.rolbypassrls AND NOT EXISTS (
            SELECT FROM pg_catalog.pg_class c
            WHERE c.relnamespace='psyche_corpus'::regnamespace
              AND pg_catalog.pg_has_role(r.oid,c.relowner,'MEMBER'))";
    let row = tx.query_opt(sql, &[&role]).await?;
    let role: String = row.ok_or(Error::Login)?.get(0);
    tx.batch_execute(&format!(
        "GRANT USAGE ON SCHEMA psyche_corpus TO {role};
         GRANT INSERT ON psyche_corpus.scopes, psyche_corpus.blobs, psyche_corpus.episodes,
             psyche_corpus.steps, psyche_corpus.refs, psyche_corpus.signals TO {role};
         GRANT EXECUTE ON FUNCTION psyche_corpus.reached(text),
             psyche_corpus.differing(bytea[],bytea[]) TO {role}"
    ))
    .await?;
    Ok(())
}

// Installations of the recall view kept no version numbers. Look for what each
// migration leaves behind. Migration 013 renames the schema, so these look at the
// former name. A later one has to look at `psyche_atropos`.
struct Step {
    done: &'static str,
    sql: &'static str,
}

/// A schema that one engine rebuilds from the ledger. A backup leaves it out and
/// a restore drops it. No SQL names two of them (`scripts/ci/check_projections.py`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Projection {
    /// The engine, by the name it commits under.
    pub engine: &'static str,
    pub schema: &'static str,
}

/// Every projection. Register a new one here before anything creates it.
pub const PROJECTIONS: [Projection; 3] = [
    Projection {
        engine: "atropos",
        schema: "psyche_atropos",
    },
    Projection {
        engine: "lachesis",
        schema: "psyche_lachesis",
    },
    Projection {
        engine: "clotho",
        schema: "psyche_clotho",
    },
];

/// The name of Atropos's schema before migration 013. An installation keeps it
/// until its recall view is next opened, and a backup can come first.
const FORMER: &str = "psyche_recall";

/// The schemas that hold only derived rows, under current and former names.
pub(crate) fn derived() -> Vec<&'static str> {
    let current = PROJECTIONS.iter().map(|projection| projection.schema);
    current.chain([FORMER]).collect()
}

/// Remove every projection. The next opening of each engine rebuilds its own.
pub(crate) async fn drop_projections(tx: &Transaction<'_>) -> Result<(), tokio_postgres::Error> {
    for schema in derived() {
        tx.batch_execute(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
            .await?;
    }
    Ok(())
}

const LACHESIS: [&str; 1] = [include_str!("../migrations/lachesis/001.sql")];
const CLOTHO: [&str; 1] = [include_str!("../migrations/clotho/001.sql")];

/// Install or upgrade the view of Lachesis or Clotho. Each engine waits only for
/// itself. Atropos has [`install_recall`], which also needs a vector width.
///
/// # Errors
/// The database holds a newer or incomplete view, or the engine has none here.
pub async fn install_projection(tx: &Transaction<'_>, engine: &str) -> Result<Projection, Error> {
    let (steps, lock): (&[&str], i32) = match engine {
        "lachesis" => (&LACHESIS, 1),
        "clotho" => (&CLOTHO, 2),
        _ => return Err(Error::Unknown),
    };
    let projection = PROJECTIONS
        .into_iter()
        .find(|projection| projection.engine == engine)
        .ok_or(Error::Unknown)?;
    let schema = projection.schema;
    tx.execute("SELECT pg_advisory_xact_lock(1886615920, $1)", &[&lock])
        .await?;
    if !upgrade(tx, schema, steps).await? {
        return Err(Error::Projection(schema));
    }
    Ok(projection)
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
    /// The column type of the shadow vectors, with its schema and width.
    pub shadow_type: String,
    /// This call added lineage. The engine has to work out the order of the
    /// existing replacements again in the same transaction.
    pub reorder: bool,
}

/// The embedding width of an installed recall view, also before its rename. It
/// waits for an install under way, because `None` tells the caller that there are
/// no words to erase.
///
/// # Errors
/// The database did not answer.
pub async fn recall_dims(
    db: &mut tokio_postgres::Client,
) -> Result<Option<i32>, tokio_postgres::Error> {
    let db = db.transaction().await?;
    db.batch_execute("SELECT pg_catalog.pg_advisory_xact_lock_shared(733621904)")
        .await?;
    for schema in ["psyche_atropos", FORMER] {
        let config = format!("{schema}.config");
        let row = db
            .query_one("SELECT to_regclass($1) IS NOT NULL", &[&config])
            .await?;
        if row.get(0) {
            let sql = format!("SELECT dims FROM {config}");
            return Ok(Some(db.query_one(&*sql, &[]).await?.get(0)));
        }
    }
    Ok(None)
}

/// How many numbers a shadow vector has: the width of every local model.
pub const SHADOW_DIMS: usize = 384;

/// Install or upgrade the recall view. `dims` is the width of owners that have
/// vectors and named none. Only the first installation stores it.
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
    let current = holds(tx, "to_regclass('psyche_atropos.config') IS NOT NULL").await?;
    let reorder = !current && !holds(tx, LINEAGE).await?;
    if current {
        // A program from before the rename can have built its own view since.
        // It would keep words that a later withdrawal no longer reaches.
        tx.batch_execute(&format!("DROP SCHEMA IF EXISTS {FORMER} CASCADE"))
            .await?;
    } else {
        if !holds(tx, "to_regclass('psyche_recall.config') IS NOT NULL").await? {
            tx.batch_execute(&sql(include_str!("../migrations/recall/001.sql")))
                .await?;
            tx.execute(
                "INSERT INTO psyche_recall.config(dims) VALUES ($1)",
                &[&dims],
            )
            .await?;
        }
        for step in RECALL {
            if !holds(tx, step.done).await? {
                tx.batch_execute(&sql(step.sql)).await?;
            }
        }
        tx.batch_execute(include_str!("../migrations/recall/013_atropos.sql"))
            .await?;
    }
    let own_widths = "EXISTS(SELECT FROM pg_catalog.pg_attribute
        WHERE attrelid='psyche_atropos.marks'::regclass AND attname='embedding_dims' AND NOT attisdropped)";
    if !holds(tx, own_widths).await? {
        tx.batch_execute(include_str!("../migrations/recall/014_owner_width.sql"))
            .await?;
    }
    if !holds(
        tx,
        "to_regclass('psyche_atropos.shadow_vectors') IS NOT NULL",
    )
    .await?
    {
        // `halfvec` takes half the room. pgvector before 0.7 does not have it.
        let half = format!(
            "to_regtype('{}.halfvec')",
            vector_schema.replace('\'', "''")
        );
        let kind = if holds(tx, format!("{half} IS NOT NULL")).await? {
            "halfvec"
        } else {
            "vector"
        };
        let column = format!("{vector_schema}.{kind}({SHADOW_DIMS})");
        let step = include_str!("../migrations/recall/015_shadow_vectors.sql");
        tx.batch_execute(&step.replace("@shadow@", &column)).await?;
    }
    // The extension can have gained `halfvec` since. The column decides.
    let shadow_type = tx
        .query_one(
            "SELECT pg_catalog.format_type(atttypid,atttypmod) FROM pg_catalog.pg_attribute
             WHERE attrelid='psyche_atropos.shadow_vectors'::regclass AND attname='embedding'",
            &[],
        )
        .await?
        .get(0);
    Ok(Recall {
        vector_schema,
        shadow_type,
        reorder,
    })
}
