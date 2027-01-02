// SPDX-License-Identifier: AGPL-3.0-only
//! Psyche's own PostgreSQL schema. Every table starts here, and the crates that
//! use the tables run these migrations. Products add theirs with [`crate::products`].
use crate::pg::{holds, upgrade};
use crate::recovery::Role;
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

/// A schema that an installation has only if it uses it. Installing, backing up,
/// restoring and refusing a later version all read this one declaration.
pub(crate) struct Store {
    pub(crate) schema: &'static str,
    /// The migrations, in order. Append only.
    steps: &'static [&'static str],
    /// Held while the tables are installed, and by an upgrade that found none.
    pub(crate) lock: &'static str,
    /// What a backup holds, in foreign-key order. An archive keeps this order.
    pub(crate) tables: &'static [&'static str],
    /// What a target makes for itself, such as its versions and the grants to its
    /// own logins. A backup knows these tables and leaves them out.
    pub(crate) local: &'static [&'static str],
    pub(crate) role: Option<Role>,
    /// One of `tables` with files of the large store, and how to select the bucket,
    /// SHA-256 and size of each. Without it a backup leaves those files out.
    /// [`Role::Files`] says the same of a table that has these three columns.
    pub(crate) large_files: Option<(&'static str, &'static str)>,
    /// A newer version made the tables, or their history has a gap.
    refused: fn() -> Error,
}

impl Store {
    /// How many versions of the tables this program knows.
    pub(crate) const fn versions(&self) -> usize {
        self.steps.len()
    }

    /// Bring the tables up to this version. Concurrent callers wait for each other.
    /// Nothing changes until the caller commits.
    pub(crate) async fn install(&self, tx: &Transaction<'_>) -> Result<(), Error> {
        let schema = self.schema;
        tx.batch_execute(self.lock).await?;
        tx.batch_execute(&format!(
            "CREATE SCHEMA IF NOT EXISTS {schema};
             CREATE TABLE IF NOT EXISTS {schema}.migrations (version integer PRIMARY KEY)"
        ))
        .await?;
        let current = upgrade(tx, schema, self.steps).await?;
        current.then_some(()).ok_or_else(self.refused)
    }

    /// Whether the tables are at this version, without changing anything.
    async fn ready(&self, db: &tokio_postgres::Client) -> Result<bool, Error> {
        // `to_regclass` refuses a login without rights on the schema. The catalog
        // answers anyone, so the refusal comes from the table itself.
        let exists = "SELECT EXISTS (SELECT FROM pg_catalog.pg_class c
            JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
            WHERE n.nspname=$1 AND c.relname='migrations')";
        let schema = self.schema;
        if !db.query_one(exists, &[&schema]).await?.get::<_, bool>(0) {
            return Ok(false);
        }
        let sql = format!("SELECT version FROM {schema}.migrations ORDER BY version");
        let rows = db.query(&*sql, &[]).await?;
        let done: Vec<i32> = rows.iter().map(|row| row.get(0)).collect();
        let known: Vec<i32> = (1..).take(self.versions()).collect();
        if !known.starts_with(&done) {
            return Err((self.refused)());
        }
        Ok(done == known)
    }
}

/// Declares each store and lists it in [`STORES`], so that none can be installed
/// and missing from a backup. Table names are written without their schema.
macro_rules! stores {
    ($($(#[$doc:meta])* $name:ident {
        schema: $schema:literal,
        lock: $lock:literal,
        steps: [$($step:literal),+ $(,)?],
        tables: [$($table:literal),+ $(,)?],
        local: [$($local:literal),* $(,)?],
        role: $role:expr,
        large_files: $large_files:expr,
        refused: $refused:expr,
    })+) => {
        $($(#[$doc])*
        pub(crate) const $name: Store = Store {
            schema: $schema,
            steps: &[$(include_str!(concat!("../migrations/", $step))),+],
            lock: concat!("SELECT pg_advisory_xact_lock(1886615909, ", $lock, ")"),
            tables: &[$(concat!($schema, ".", $table)),+],
            local: &[concat!($schema, ".migrations"), $(concat!($schema, ".", $local)),*],
            role: $role,
            large_files: $large_files,
            refused: || $refused,
        };)+

        /// Every store. An archive holds the tables of [`optional`] in this order.
        pub(crate) const STORES: &[&Store] = &[$(&$name),+];
    };
}

stores! {
    /// What is collected to teach models later. It names no table of another
    /// schema, so an installation without it is complete.
    CORPUS {
        schema: "psyche_corpus",
        lock: 1668248176,
        steps: ["corpus/001.sql", "corpus/002.sql"],
        tables: ["scopes", "blobs", "episodes", "steps", "refs", "signals", "datasets"],
        local: [],
        role: None,
        large_files: None,
        refused: Error::Corpus,
    }
    /// The conversations of an installation that keeps them here and not as files.
    /// They come back as they were: nothing derived can rebuild them.
    SESSION {
        schema: "psyche_session",
        lock: 1936028526,
        steps: ["session/001.sql"],
        tables: ["sessions", "lines"],
        local: [],
        role: None,
        large_files: None,
        refused: Error::Session,
    }
    /// Who holds which large file. Every installation that keeps any has it in its
    /// plan without naming it.
    FILES {
        schema: "psyche_files",
        lock: 1718185075,
        steps: ["files/001.sql"],
        tables: ["objects"],
        local: [],
        role: Some(Role::Files),
        large_files: None,
        refused: Error::Files,
    }
    /// What devices captured, and when. An installation has it only if its owner
    /// turned capture on.
    CAPTURE {
        schema: "psyche_capture",
        lock: 1667330164,
        steps: ["capture/001.sql", "capture/002.sql"],
        tables: ["originals", "coverage", "recorders"],
        local: [],
        role: None,
        large_files: Some((
            "psyche_capture.originals",
            "SELECT DISTINCT 'files',f->>'sha256',(f->>'size')::bigint
             FROM psyche_capture.originals,jsonb_array_elements(files) f",
        )),
        refused: Error::Capture,
    }
    /// The originals of messages that were read in. An installation can read
    /// nothing in.
    INGEST {
        schema: "psyche_ingest",
        lock: 1768842611,
        steps: ["ingest/001.sql", "ingest/002.sql"],
        tables: ["accounts", "rooms", "messages", "versions", "attachments"],
        local: ["access"],
        role: None,
        large_files: Some((
            "psyche_ingest.attachments",
            "SELECT DISTINCT 'files',sha256,size FROM psyche_ingest.attachments
             WHERE sha256 IS NOT NULL",
        )),
        refused: Error::Ingest,
    }
    /// Separate so archives from before browser provenance keep their column order.
    BROWSER {
        schema: "psyche_browser",
        lock: 1651666807,
        steps: ["browser/001.sql"],
        tables: ["links"],
        local: [],
        role: None,
        large_files: None,
        refused: Error::Capture,
    }
    /// The records of a product's clock, deliveries and approvals, then the sources
    /// that they came from. Recovery handles these rows itself (see [`optional`]).
    BACKEND {
        schema: "psyche_backend",
        lock: 1650549605,
        steps: ["backend/001.sql", "backend/002.sql"],
        tables: ["rows", "links"],
        local: ["access", "restored"],
        role: None,
        large_files: None,
        refused: Error::Backend,
    }
}

/// The stores that recovery treats alike. [`BACKEND`] keeps several stores apart
/// in one table and stands earlier in an archive, so it has steps of its own.
pub(crate) fn optional() -> impl Iterator<Item = &'static Store> {
    let alike = |store: &&Store| store.schema != BACKEND.schema;
    STORES.iter().copied().filter(alike)
}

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
    BACKEND.install(tx).await
}

/// Bring the tables of the conversations up to this version. Concurrent callers
/// wait for each other. Nothing changes until the caller commits.
///
/// # Errors
/// Fails if a newer version made the tables or PostgreSQL refuses.
pub async fn install_session(tx: &Transaction<'_>) -> Result<(), Error> {
    SESSION.install(tx).await
}

/// Bring the records of large files up to this version. Concurrent callers wait
/// for each other. Nothing changes until the caller commits.
pub async fn install_files(tx: &Transaction<'_>) -> Result<(), Error> {
    FILES.install(tx).await
}

/// Bring the originals of captures up to this version. Concurrent callers wait for
/// each other. Nothing changes until the caller commits.
///
/// # Errors
/// Fails if a newer version made the tables or PostgreSQL refuses.
pub async fn install_capture(tx: &Transaction<'_>) -> Result<(), Error> {
    CAPTURE.install(tx).await
}

/// Install provenance only for a browser that keeps originals.
///
/// # Errors
/// Fails if a newer version made the tables or PostgreSQL refuses.
pub async fn install_browser(tx: &Transaction<'_>) -> Result<(), Error> {
    FILES.install(tx).await?;
    BROWSER.install(tx).await
}

/// Remove only originals that the browser made from this exact journal line.
/// The seat holds the withdrawal marker. Keep file names until the journal sweep
/// has released its own copies, even across a crash between the two commits.
///
/// # Errors
/// A failed deletion aborts the seat withdrawal too.
pub async fn withdraw_browser(
    tx: &Transaction<'_>,
    seat: i64,
    source: &str,
) -> Result<(), tokio_postgres::Error> {
    if !source.starts_with("line/")
        || !tx
            .query_one(
                "SELECT to_regclass('psyche_browser.links') IS NOT NULL",
                &[],
            )
            .await?
            .get::<_, bool>(0)
    {
        return Ok(());
    }
    let sql = "WITH gone AS (
        UPDATE psyche_browser.links l SET withdrawn=true
        FROM psyche_seat.seats s
        WHERE s.id=$1 AND l.journal=s.name AND l.sources @> ARRAY[$2::text] AND NOT l.withdrawn
        RETURNING l.product,l.person,l.id,l.arrived,l.owner),
        unheld AS (
            DELETE FROM psyche_files.objects f USING gone g
            WHERE f.kind='browser' AND f.owner=g.owner AND f.holder=g.arrived::text)
        DELETE FROM psyche_capture.originals o USING gone g
        WHERE (o.product,o.person,o.id,o.arrived)=(g.product,g.person,g.id,g.arrived)";
    tx.execute(sql, &[&seat, &source]).await?;
    Ok(())
}

/// Whether the backend tables are at this version, without changing anything. A
/// login that was granted a store can ask.
///
/// # Errors
/// Fails if a newer version made the tables or this login may not read them.
pub async fn backend_ready(db: &tokio_postgres::Client) -> Result<bool, Error> {
    BACKEND.ready(db).await
}

/// Bring the originals of read messages up to this version. Concurrent callers
/// wait for each other. Nothing changes until the caller commits.
///
/// # Errors
/// Fails if a newer version made the tables or PostgreSQL refuses.
pub async fn install_ingest(tx: &Transaction<'_>) -> Result<(), Error> {
    INGEST.install(tx).await
}

/// Whether the ingest tables are at this version, without changing anything. A
/// login that was granted the originals of a person can ask.
///
/// # Errors
/// Fails if a newer version made the tables or this login may not read them.
pub async fn ingest_ready(db: &tokio_postgres::Client) -> Result<bool, Error> {
    INGEST.ready(db).await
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
    CORPUS.install(tx).await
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
    if !holds(
        tx,
        "to_regprocedure('psyche_atropos.stem(text)') IS NOT NULL",
    )
    .await?
    {
        tx.batch_execute(include_str!(
            "../migrations/recall/016_korean_particles.sql"
        ))
        .await?;
    }
    let nouns = "psyche_atropos.stem('고속도로')='고속도로'";
    if !holds(tx, nouns).await? {
        tx.batch_execute(include_str!("../migrations/recall/017_korean_nouns.sql"))
            .await?;
    }
    let bounded = "to_regprocedure('psyche_atropos.name_key(text)') IS NOT NULL";
    if !holds(tx, bounded).await? {
        tx.batch_execute(include_str!("../migrations/recall/018_index_limits.sql"))
            .await?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet, HashSet};

    /// The SQL files under `migrations/`, by folder and in the order of their numbers.
    fn folders() -> BTreeMap<String, Vec<String>> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let mut found = BTreeMap::new();
        for folder in std::fs::read_dir(root).unwrap().map(Result::unwrap) {
            if !folder.file_type().unwrap().is_dir() {
                continue;
            }
            let files = std::fs::read_dir(folder.path()).unwrap();
            let mut files: Vec<_> = files.map(|file| file.unwrap().path()).collect();
            files.retain(|file| file.extension().is_some_and(|kind| kind == "sql"));
            files.sort();
            let texts = files
                .iter()
                .map(|file| std::fs::read_to_string(file).unwrap());
            let name = folder.file_name().into_string().unwrap();
            found.insert(name, texts.collect());
        }
        found
    }

    /// The tables that `steps` leave behind.
    fn created(steps: &[&str]) -> BTreeSet<String> {
        let mut tables = BTreeSet::new();
        for line in steps.iter().flat_map(|sql| sql.lines()) {
            let words: Vec<_> = line.split_whitespace().collect();
            let lower = line.trim_start().to_ascii_lowercase();
            assert!(
                !lower.starts_with("drop table") && !lower.contains(" rename to "),
                "teach this test about: {line}"
            );
            if lower.starts_with("create ") && lower.contains(" table ") {
                let at = words
                    .iter()
                    .position(|word| word.eq_ignore_ascii_case("table"));
                let name = words[at.unwrap() + 1].split('(').next().unwrap();
                assert!(name.contains('.'), "name the schema: {line}");
                tables.insert(name.to_owned());
            }
        }
        tables
    }

    #[test]
    fn every_migration_folder_is_installed_completely() {
        let mut folders = folders();
        // `install_recall` looks at what each step leaves behind instead.
        assert!(folders.remove("recall").is_some());
        let apart = [
            ("seat", &SEAT[..]),
            ("fleet", &FLEET),
            ("lachesis", &LACHESIS),
            ("clotho", &CLOTHO),
        ];
        let stores = STORES
            .iter()
            .map(|store| (store.schema.strip_prefix("psyche_").unwrap(), store.steps));
        for (folder, steps) in stores.chain(apart) {
            let files = folders.remove(folder);
            assert!(files.is_some_and(|files| files == steps), "{folder}");
        }
        assert!(folders.is_empty(), "declare a store for {folders:?}");
    }

    #[test]
    fn a_backup_knows_every_table_of_every_store() {
        for store in STORES {
            let migrations = format!("{}.migrations", store.schema);
            let mut declared: BTreeSet<_> = store.tables.iter().map(|t| (*t).to_owned()).collect();
            assert!(store.local.iter().all(|t| declared.insert((*t).to_owned())));
            assert!(declared.remove(&migrations));
            assert_eq!(declared, created(store.steps), "{}", store.schema);
            if let Some((table, sql)) = store.large_files {
                assert!(
                    store.tables.contains(&table) && sql.contains(table),
                    "{table}"
                );
            }
        }
    }

    #[test]
    fn the_order_in_an_archive_and_the_locks_stay() {
        let order: Vec<_> = optional().flat_map(|store| store.tables).copied().collect();
        let archive = [
            "psyche_corpus.scopes",
            "psyche_corpus.blobs",
            "psyche_corpus.episodes",
            "psyche_corpus.steps",
            "psyche_corpus.refs",
            "psyche_corpus.signals",
            "psyche_corpus.datasets",
            "psyche_session.sessions",
            "psyche_session.lines",
            "psyche_files.objects",
            "psyche_capture.originals",
            "psyche_capture.coverage",
            "psyche_capture.recorders",
            "psyche_ingest.accounts",
            "psyche_ingest.rooms",
            "psyche_ingest.messages",
            "psyche_ingest.versions",
            "psyche_ingest.attachments",
        ];
        // A new store goes after these, before the one that recovery handles itself.
        assert!(order.starts_with(&archive), "{order:?}");
        assert_eq!(
            BACKEND.tables,
            ["psyche_backend.rows", "psyche_backend.links"]
        );
        assert!(BACKEND.local.contains(&crate::recovery::postgres::RESTORED));
        let locks: HashSet<_> = STORES.iter().map(|store| store.lock).collect();
        assert_eq!(locks.len(), STORES.len());
        assert_eq!(
            CORPUS.lock,
            "SELECT pg_advisory_xact_lock(1886615909, 1668248176)"
        );
    }
}
