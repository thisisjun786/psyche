// SPDX-License-Identifier: AGPL-3.0-only
//! Host-side registration of product-owned, source-linked PostgreSQL tables.
use crate::recovery::Error;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use tokio_postgres::{Client, Transaction};

pub(crate) fn identifier(s: &str) -> bool {
    s.len() <= 63
        && s.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn namespace(s: &str) -> bool {
    s.len() <= 63 && s.strip_prefix("product_").is_some_and(identifier)
}

// Compile a small, additive SQL grammar. Never send product text to the owner
// connection, even for a single statement (expressions can call functions).
fn column(input: &str) -> Result<String, Error> {
    let words = input.split_ascii_whitespace().collect::<Vec<_>>();
    let [name, ty] = words.as_slice() else {
        return Err(Error::Registration);
    };
    if !identifier(name)
        || matches!(*name, "seat" | "source")
        || !matches!(
            *ty,
            "text" | "bigint" | "integer" | "boolean" | "jsonb" | "timestamptz" | "uuid" | "bytea"
        )
    {
        return Err(Error::Registration);
    }
    Ok(format!(r#""{name}" {ty}"#))
}

async fn apply<'a>(
    tx: &Transaction<'_>,
    product: &str,
    schema: &str,
    sql: &'a str,
) -> Result<Option<&'a str>, Error> {
    let sql = sql.trim().trim_end_matches(';').trim_end();
    if let Some(create) = sql.strip_prefix("CREATE TABLE ") {
        let (table, fields) = create
            .strip_suffix(')')
            .and_then(|s| s.split_once('('))
            .ok_or(Error::Registration)?;
        let table = table.trim();
        if !identifier(table) {
            return Err(Error::Registration);
        }
        let fields = fields
            .split(',')
            .map(column)
            .collect::<Result<Vec<_>, _>>()?
            .join(",");
        let relation = format!(r#"{schema}."{table}""#);
        tx.batch_execute(&format!(
            "CREATE TABLE {relation} (seat bigint NOT NULL, source text NOT NULL, {fields});
             CREATE INDEX ON {relation} USING hash (source);
             ALTER TABLE {relation} ENABLE ROW LEVEL SECURITY;
             CREATE POLICY product_scope ON {relation}
               USING (psyche_product.visible(CURRENT_USER, seat, '{product}'));
             CREATE TRIGGER product_source AFTER INSERT OR UPDATE ON {relation}
               FOR EACH ROW EXECUTE FUNCTION psyche_product.check_source()"
        ))
        .await?;
        Ok(Some(table))
    } else {
        let (table, field) = sql
            .strip_prefix("ALTER TABLE ")
            .and_then(|s| s.split_once(" ADD COLUMN "))
            .ok_or(Error::Registration)?;
        if !identifier(table) {
            return Err(Error::Registration);
        }
        tx.batch_execute(&format!(
            r#"ALTER TABLE {schema}."{table}" ADD COLUMN {}"#,
            column(field)?
        ))
        .await?;
        Ok(None)
    }
}

async fn registration(db: &mut Client) -> Result<Transaction<'_>, Error> {
    let tx = db.transaction().await?;
    tx.batch_execute(
        "SET LOCAL search_path = pg_catalog;
        LOCK TABLE psyche_product.history IN SHARE ROW EXCLUSIVE MODE",
    )
    .await?;
    Ok(tx)
}

async fn registered_namespaces(tx: &Transaction<'_>, product: &str) -> Result<Vec<String>, Error> {
    let rows = tx
        .query(
            "SELECT DISTINCT namespace FROM psyche_product.history WHERE product=$1",
            &[&product],
        )
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// Pass the host's stable product ID and the complete `Contract::schemas`.
/// Each namespace has an independent, append-only history starting at one.
pub async fn migrate(
    db: &mut Client,
    product: &str,
    schemas: &BTreeMap<String, Vec<String>>,
) -> Result<(), Error> {
    if !identifier(product) {
        return Err(Error::Registration);
    }
    let tx = registration(db).await?;
    for name in registered_namespaces(&tx, product).await? {
        if !schemas.contains_key(&name) {
            return Err(Error::Registration);
        }
    }
    for (schema, scripts) in schemas {
        if !namespace(schema) || scripts.is_empty() {
            return Err(Error::Registration);
        }
        let history = tx
            .query(
                "SELECT product,version,checksum FROM psyche_product.history
            WHERE namespace=$1 ORDER BY version",
                &[schema],
            )
            .await?;
        if history.len() > scripts.len() {
            return Err(Error::Registration);
        }
        if history.is_empty() {
            tx.batch_execute(&format!("CREATE SCHEMA {schema}")).await?;
        }
        for (i, sql) in scripts.iter().enumerate() {
            let version = (i + 1) as i64;
            let hash = base16ct::lower::encode_string(&Sha256::digest(sql.as_bytes()));
            if let Some(row) = history.get(i) {
                if row.get::<_, &str>(0) != product
                    || row.get::<_, i64>(1) != version
                    || row.get::<_, &str>(2) != hash
                {
                    return Err(Error::Mismatch(format!("{schema} migration {version}")));
                }
                continue;
            }
            let table = apply(&tx, product, schema, sql).await?;
            tx.execute("INSERT INTO psyche_product.history(namespace,product,version,checksum,created_table)
                VALUES ($1,$2,$3,$4,$5)", &[schema,&product,&version,&hash,&table]).await?;
        }
        if history.len() < scripts.len() {
            for row in tx
                .query(
                    "SELECT r.rolname FROM psyche_product.access a
                JOIN pg_catalog.pg_roles r ON r.oid=a.principal WHERE a.product=$1",
                    &[&product],
                )
                .await?
            {
                grant(&tx, schema, row.get(0)).await?;
            }
        }
    }
    tx.commit().await?;
    Ok(())
}

async fn grant(tx: &Transaction<'_>, schema: &str, role: &str) -> Result<(), Error> {
    if !namespace(schema) || !identifier(role) || role.starts_with("pg_") {
        return Err(Error::Registration);
    }
    tx.batch_execute(&format!(
        r#"GRANT USAGE ON SCHEMA {schema} TO "{role}";
        GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA {schema} TO "{role}""#
    ))
    .await?;
    Ok(())
}

/// Bind an existing, dedicated, unprivileged role to one product and seat name.
/// The host repeats this on a fresh target. Archive data cannot grant access.
pub async fn bind(db: &mut Client, product: &str, seat: &str, role: &str) -> Result<(), Error> {
    let tx = registration(db).await?;
    let schemas = registered_namespaces(&tx, product).await?;
    let sql = "INSERT INTO psyche_product.access
        SELECT oid,$2,$3 FROM pg_catalog.pg_roles WHERE rolname=$1 AND NOT rolsuper AND NOT rolbypassrls
        AND NOT rolcreaterole AND rolname<>current_user
        AND NOT EXISTS (SELECT FROM pg_catalog.pg_auth_members WHERE member=pg_roles.oid)
        ON CONFLICT (principal) DO UPDATE SET product=excluded.product
          WHERE access.product=excluded.product AND access.seat_name=excluded.seat_name";
    if schemas.is_empty() || tx.execute(sql, &[&role, &product, &seat]).await? != 1 {
        return Err(Error::Registration);
    }
    for schema in schemas {
        grant(&tx, &schema, role).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Narrow the application transaction to a seat. RLS also checks the role's binding.
pub async fn scope(tx: &Transaction<'_>, seat: i64) -> Result<(), Error> {
    tx.query_one(
        "SELECT pg_catalog.set_config('app.seat_id',$1,true)",
        &[&seat.to_string()],
    )
    .await?;
    Ok(())
}

pub(crate) fn relation(name: &str) -> bool {
    name.split_once('.')
        .is_some_and(|(schema, table)| namespace(schema) && identifier(table))
}
