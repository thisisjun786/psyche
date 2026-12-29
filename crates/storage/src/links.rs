// SPDX-License-Identifier: AGPL-3.0-only
//! Disposable projections of live seat provenance and memory dependencies.

pub use crate::memory::dependencies;
pub use dependencies::restore_dependencies;

use reqwest::{Client as Http, RequestBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio_postgres::{Client, GenericClient};
use url::Url;

/// The host supplies the authenticated seat, engine and `[product, person, agent]`.
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub seat: i64,
    pub engine: &'a str,
    pub owner: [&'a str; 3],
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub parent: String,
    pub child: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Source {
    Postgres,
    Neo4j,
}

pub struct Answer {
    pub links: Vec<Link>,
    pub source: Source,
}

#[derive(Debug, thiserror::Error)]
pub enum RebuildError {
    #[error("cannot read the PostgreSQL seat")]
    Postgres(#[from] tokio_postgres::Error),
    #[error("Neo4j staging unavailable")]
    Unavailable,
    #[error("staged links differ from the PostgreSQL seat")]
    Mismatch,
    #[error("Neo4j commit unconfirmed; read back before retrying")]
    Unconfirmed,
}

pub struct Neo4j {
    http: Http,
    query: Url,
}

impl Scope<'_> {
    // Keep the product, person, agent and engine names out of the graph.
    fn key(self) -> String {
        let mut key = Sha256::new();
        key.update(self.seat.to_be_bytes());
        for part in [self.engine, self.owner[0], self.owner[1], self.owner[2]] {
            key.update((part.len() as u64).to_be_bytes());
            key.update(part);
        }
        base16ct::lower::encode_string(&key.finalize())
    }

    async fn current(self, pg: &impl GenericClient) -> Result<Vec<Link>, tokio_postgres::Error> {
        // External inputs have no owner row. A record used as an input must
        // itself be readable in this stream, even if the child is readable.
        let rows = pg
            .query(
                "WITH visible AS (
                    SELECT r.seq, s.id FROM psyche_seat.records r
                    JOIN psyche_seat.sources s ON s.seat=r.seat AND s.id='record:'||r.seq
                    WHERE r.seat=$1 AND r.engine=$2 AND r.owner=$3 AND s.fallen IS NULL
                 )
                 SELECT e.parent, child.id FROM psyche_seat.edges e
                 JOIN visible child ON child.seq=e.child
                 JOIN psyche_seat.sources p ON p.seat=e.seat AND p.id=e.parent
                 WHERE e.seat=$1 AND p.fallen IS NULL
                   AND (e.parent NOT LIKE 'record:%' OR e.parent IN (SELECT id FROM visible))",
                &[&self.seat, &self.engine, &&self.owner[..]],
            )
            .await?;
        let mut links: Vec<_> = rows
            .into_iter()
            .map(|row| Link {
                parent: row.get(0),
                child: row.get(1),
            })
            .collect();
        links.sort_unstable();
        Ok(links)
    }
}

impl Answer {
    fn checked(original: Vec<Link>, projected: Option<Vec<Link>>) -> Self {
        match projected {
            Some(links) if links == original => Self {
                links,
                source: Source::Neo4j,
            },
            _ => Self {
                links: original,
                source: Source::Postgres,
            },
        }
    }
}

// The readback is the same MATCH used for normal reads. Count after each
// write so that an empty old or new projection does not stop the query.
const READ: &str = "
    MATCH (p:PsycheSource {scope:$scope})-[:PSYCHE_DERIVES]->(c:PsycheSource {scope:$scope})
    RETURN {parent:p.id, child:c.id}";
const STAGE: &str = "
    MATCH (:PsycheSource {scope:$scope})-[r:PSYCHE_DERIVES]->(:PsycheSource {scope:$scope})
    DELETE r WITH count(*) AS removed
    MATCH (n:PsycheSource {scope:$scope}) DELETE n WITH count(*) AS cleared
    UNWIND $links AS link
    MERGE (p:PsycheSource {scope:$scope, id:link.parent})
    MERGE (c:PsycheSource {scope:$scope, id:link.child})
    MERGE (p)-[:PSYCHE_DERIVES]->(c)
    WITH count(*) AS written";

#[derive(Serialize)]
struct Query<'a> {
    statement: &'a str,
    parameters: Parameters<'a>,
}

#[derive(Serialize)]
struct Parameters<'a> {
    scope: String,
    links: &'a [Link],
}

#[derive(Deserialize)]
struct Reply {
    data: Option<Data>,
    transaction: Option<Transaction>,
    #[serde(default)]
    errors: Vec<serde::de::IgnoredAny>,
    #[serde(default)]
    bookmarks: Vec<String>,
}

#[derive(Deserialize)]
struct Data {
    values: Vec<[Link; 1]>,
}

#[derive(Deserialize)]
struct Transaction {
    id: String,
}

impl Reply {
    async fn send(request: RequestBuilder) -> Option<Self> {
        let response = request.send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        response.json().await.ok()
    }

    fn links(self) -> Option<Vec<Link>> {
        if !self.errors.is_empty() {
            return None;
        }
        let mut links: Vec<_> = self.data?.values.into_iter().map(|[link]| link).collect();
        links.sort_unstable();
        Some(links)
    }
}

impl Neo4j {
    /// Supply a client configured by the host for authentication and the
    /// single-server Query API URL ending in `/db/<database>/query/v2`.
    /// Use one dedicated graph database per PostgreSQL store.
    pub fn new(http: Http, query: Url) -> Self {
        Self { http, query }
    }

    /// Check PostgreSQL last so a slow graph cannot hide a new withdrawal.
    /// A Postgres result signals the host to schedule a separate rebuild.
    pub async fn read(
        &self,
        pg: &Client,
        scope: Scope<'_>,
    ) -> Result<Answer, tokio_postgres::Error> {
        let projected = self.projected(scope).await;
        Ok(Answer::checked(scope.current(pg).await?, projected))
    }

    /// Serialize with seat writers so a withdrawal cannot race publication.
    pub async fn rebuild(&self, pg: &mut Client, scope: Scope<'_>) -> Result<(), RebuildError> {
        let tx = pg.transaction().await?;
        tx.query_one(
            "SELECT id FROM psyche_seat.seats WHERE id=$1 FOR UPDATE",
            &[&scope.seat],
        )
        .await?;
        let original = scope.current(&tx).await?;
        self.replace(scope, &original).await
    }

    async fn projected(&self, scope: Scope<'_>) -> Option<Vec<Link>> {
        self.request(
            self.query.clone(),
            READ,
            scope,
            &[],
            Duration::from_millis(250),
        )
        .await?
        .links()
    }

    async fn request(
        &self,
        url: Url,
        statement: &str,
        scope: Scope<'_>,
        links: &[Link],
        timeout: Duration,
    ) -> Option<Reply> {
        let query = Query {
            statement,
            parameters: Parameters {
                scope: scope.key(),
                links,
            },
        };
        Reply::send(self.http.post(url).timeout(timeout).json(&query)).await
    }

    async fn replace(&self, scope: Scope<'_>, original: &[Link]) -> Result<(), RebuildError> {
        const WAIT: Duration = Duration::from_secs(5);
        let mut tx = self.query.clone();
        tx.path_segments_mut()
            .map_err(|_| RebuildError::Unavailable)?
            .pop_if_empty()
            .push("tx");
        let mut staged = self
            .request(tx.clone(), &format!("{STAGE}{READ}"), scope, original, WAIT)
            .await
            .ok_or(RebuildError::Unavailable)?;
        let id = staged
            .transaction
            .take()
            .ok_or(RebuildError::Unavailable)?
            .id;
        if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric()) {
            return Err(RebuildError::Unavailable);
        }
        tx.path_segments_mut().unwrap().push(&id);
        if staged.links().as_deref() != Some(original) {
            // An uncommitted transaction also expires if rollback is unreachable.
            let _ = self.http.delete(tx).timeout(WAIT).send().await;
            return Err(RebuildError::Mismatch);
        }
        tx.path_segments_mut().unwrap().push("commit");
        let commit = self
            .http
            .post(tx)
            .timeout(WAIT)
            .header(reqwest::header::CONTENT_TYPE, "application/json");
        let reply = Reply::send(commit).await.ok_or(RebuildError::Unconfirmed)?;
        if reply.errors.is_empty() && !reply.bookmarks.is_empty() {
            Ok(())
        } else {
            Err(RebuildError::Unconfirmed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        routing::{delete, post},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    const SCOPE: Scope<'_> = Scope {
        seat: 7,
        engine: "engine",
        owner: ["product", "person", "agent"],
    };
    const WRONG: &str =
        r#"{"data":{"values":[[{"parent":"in","child":"record:8"}]]},"transaction":{"id":"test"}}"#;
    const EXACT: &str =
        r#"{"data":{"values":[[{"parent":"in","child":"record:7"}]]},"transaction":{"id":"test"}}"#;

    fn original() -> Vec<Link> {
        vec![Link {
            parent: "in".into(),
            child: "record:7".into(),
        }]
    }

    async fn graph(routes: Router) -> Neo4j {
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/query/v2", socket.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(socket, routes).await.unwrap() });
        Neo4j::new(
            crate::http_client::builder().no_proxy().build().unwrap(),
            url.parse().unwrap(),
        )
    }

    #[tokio::test]
    async fn only_an_exact_answer_can_come_from_the_graph() {
        for (response, source) in [
            (EXACT, Source::Neo4j),
            (WRONG, Source::Postgres),
            (r#"{"errors":[{"code":"failed"}]}"#, Source::Postgres),
            ("invalid", Source::Postgres),
        ] {
            let neo =
                graph(Router::new().route("/query/v2", post(move || async move { response })))
                    .await;
            let answer = Answer::checked(original(), neo.projected(SCOPE).await);
            assert_eq!(answer.source, source);
            assert_eq!(answer.links, original());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_graph_cannot_hold_the_answer() {
        let neo = graph(Router::new().route("/query/v2", post(std::future::pending::<()>))).await;
        let projection = tokio::time::timeout(Duration::from_secs(1), neo.projected(SCOPE))
            .await
            .unwrap();
        assert_eq!(
            Answer::checked(original(), projection).source,
            Source::Postgres
        );
    }

    #[tokio::test]
    async fn an_unacknowledged_commit_requires_readback() {
        let neo = graph(
            Router::new()
                .route("/query/v2/tx", post(|| async { EXACT }))
                .route("/query/v2/tx/test/commit", post(|| async { "{}" })),
        )
        .await;
        assert!(matches!(
            neo.replace(SCOPE, &original()).await,
            Err(RebuildError::Unconfirmed)
        ));
    }

    #[tokio::test]
    async fn one_difference_rolls_back_without_replacing_the_current_projection() {
        let committed = Arc::new(AtomicBool::new(false));
        let rolled_back = Arc::new(AtomicBool::new(false));
        let commit = committed.clone();
        let rollback = rolled_back.clone();
        let neo = graph(
            Router::new()
                .route("/query/v2/tx", post(|| async { WRONG }))
                .route(
                    "/query/v2/tx/test",
                    delete(move || async move {
                        rollback.store(true, Ordering::SeqCst);
                    }),
                )
                .route(
                    "/query/v2/tx/test/commit",
                    post(move || async move {
                        commit.store(true, Ordering::SeqCst);
                    }),
                ),
        )
        .await;
        assert!(matches!(
            neo.replace(SCOPE, &original()).await,
            Err(RebuildError::Mismatch)
        ));
        assert!(rolled_back.load(Ordering::SeqCst));
        assert!(!committed.load(Ordering::SeqCst));
    }
}
