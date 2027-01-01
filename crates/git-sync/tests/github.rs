// SPDX-License-Identifier: AGPL-3.0-only
//! The GitHub host against a local server that answers as GitHub documents.
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, put};
use axum::{Json, Router};
use psys_git_sync::github::{GitHub, Offer};
use psys_git_sync::journal::Journal;
use psys_git_sync::landing::*;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const HEAD: &str = "1111111111111111111111111111111111111111";
const OLD: &str = "2222222222222222222222222222222222222222";
const MERGE: &str = "3333333333333333333333333333333333333333";
const TOKEN: &str = "a-secret-token";

#[derive(Default)]
struct Server {
    merged: bool,
    /// Pages of 100 runs that pass before the interesting ones.
    crowd: usize,
    runs: Vec<Value>,
    statuses: Vec<Value>,
    /// The answer to a merge, and whether it still goes through.
    merge: Option<(u16, bool)>,
    merges: Vec<Value>,
}

type Shared = Arc<Mutex<Server>>;

fn check(id: u64, name: &str, commit: &str, conclusion: Value) -> Value {
    json!({"id": id, "name": name, "head_sha": commit, "status": "completed",
           "conclusion": conclusion, "app": {"slug": "github-actions"}})
}

async fn pull(State(server): State<Shared>, headers: HeaderMap) -> (StatusCode, Json<Value>) {
    if headers["authorization"] != format!("Bearer {TOKEN}") {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"message": "Bad credentials"})),
        );
    }
    let merged = server.lock().unwrap().merged;
    let state = if merged { "closed" } else { "open" };
    let pull = json!({"state": state, "merged": merged, "merge_commit_sha": MERGE,
                      "head": {"sha": HEAD, "ref": "feat"}, "base": {"sha": OLD, "ref": "main"}});
    (StatusCode::OK, Json(pull))
}

fn page(all: &[Value], query: &HashMap<String, String>) -> Vec<Value> {
    let number = |name: &str| query[name].parse::<usize>().unwrap();
    let (size, page) = (number("per_page"), number("page"));
    all.iter()
        .skip((page - 1) * size)
        .take(size)
        .cloned()
        .collect()
}

async fn runs(
    State(server): State<Shared>,
    Path(commit): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Json<Value> {
    assert_eq!(commit, HEAD);
    let server = server.lock().unwrap();
    let mut all: Vec<_> = (0..server.crowd as u64 * 100)
        .map(|n| check(n, &format!("crowd{n}"), HEAD, "success".into()))
        .collect();
    all.extend(server.runs.clone());
    Json(json!({"total_count": all.len(), "check_runs": page(&all, &query)}))
}

async fn statuses(
    State(server): State<Shared>,
    Query(query): Query<HashMap<String, String>>,
) -> Json<Value> {
    Json(page(&server.lock().unwrap().statuses, &query).into())
}

async fn merge(State(server): State<Shared>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    let mut server = server.lock().unwrap();
    server.merges.push(body);
    let (status, through) = server.merge.unwrap_or((200, true));
    server.merged |= through;
    let body = if status == 200 {
        json!({"sha": MERGE, "merged": true, "message": "Pull Request successfully merged"})
    } else {
        json!({"message": "Head branch was modified"})
    };
    (StatusCode::from_u16(status).unwrap(), Json(body))
}

async fn start(server: Server, token: &str) -> (GitHub, Shared) {
    let server = Arc::new(Mutex::new(server));
    let at = |path| format!("/api/v3/repos/harbor/log/{path}");
    let router = Router::new()
        .route(&at("pulls/7"), get(pull))
        .route(&at("pulls/7/merge"), put(merge))
        .route(&at("commits/{commit}/check-runs"), get(runs))
        .route(&at("commits/{commit}/statuses"), get(statuses))
        .with_state(server.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}/api/v3", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let host = GitHub::new(&api, "harbor", "log", token.into()).unwrap();
    (host, server)
}

fn named(names: &[&str]) -> Required {
    Required::Named(names.iter().map(|name| (*name).into()).collect())
}

fn passing() -> Server {
    Server {
        runs: vec![check(1, "test", HEAD, "success".into())],
        ..Server::default()
    }
}

#[tokio::test]
async fn a_green_pull_request_is_merged_at_its_reviewed_commit() {
    let (host, server) = start(passing(), TOKEN).await;
    let landed = land(&host, "7", HEAD, &named(&["test"])).await.unwrap();
    assert_eq!((&*landed.merge_commit, landed.already), (MERGE, false));
    assert_eq!(landed.base_branch, "main");
    let merges = server.lock().unwrap().merges.clone();
    assert_eq!(merges, [json!({"sha": HEAD, "merge_method": "merge"})]);
    assert!(
        land(&host, "7", HEAD, &named(&["test"]))
            .await
            .unwrap()
            .already
    );
    assert_eq!(server.lock().unwrap().merges.len(), 1);
}

#[tokio::test]
async fn every_page_and_both_kinds_of_checks_are_read() {
    let mut full = passing();
    full.crowd = 2;
    full.runs.extend([
        check(301, "lint", HEAD, "failure".into()),
        check(302, "lint", HEAD, Value::Null),
        check(303, "skipped", HEAD, "skipped".into()),
        check(304, "old", OLD, "success".into()),
    ]);
    full.statuses = vec![
        json!({"id": 2, "context": "deploy", "state": "success"}),
        json!({"id": 1, "context": "deploy", "state": "pending"}),
    ];
    let (host, server) = start(full, TOKEN).await;
    let pending = |result| match result {
        Err(NotLanded::Pending(names)) => names.into_iter().collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    let done = named(&["test", "deploy", "skipped", "crowd150", "old", "never"]);
    assert_eq!(
        pending(land(&host, "7", HEAD, &done).await),
        ["never", "old"]
    );
    let all = land(&host, "7", HEAD, &Required::Everything).await;
    assert_eq!(pending(all), ["lint"]);
    assert_eq!(server.lock().unwrap().merges, Vec::<Value>::new());
}

#[tokio::test]
async fn a_lost_answer_is_looked_up_before_anything_else() {
    let required = named(&["test"]);
    for (answer, through, expected) in [
        (502, true, "merged"),
        (502, false, "unknown"),
        (409, false, "refused"),
        (405, false, "refused"),
    ] {
        let mut server = passing();
        server.merge = Some((answer, through));
        let (host, server) = start(server, TOKEN).await;
        let got = match land(&host, "7", HEAD, &required).await {
            Ok(landed) if landed.merge_commit == MERGE => "merged",
            Err(NotLanded::Unknown(_)) => "unknown",
            Err(NotLanded::Before(HostError::Refused(_))) => "refused",
            other => panic!("{other:?}"),
        };
        assert_eq!(got, expected, "{answer} {through}");
        assert_eq!(server.lock().unwrap().merges.len(), 1);
    }
}

#[tokio::test]
async fn a_wrong_token_or_address_merges_nothing_and_stays_secret() {
    let (host, _) = start(passing(), "another-secret").await;
    let error = land(&host, "7", HEAD, &Required::Nothing)
        .await
        .unwrap_err();
    let text = format!("{error} {error:?}");
    assert!(text.contains("401: Bad credentials") && !text.contains("another-secret"));
    assert!(host.proposal("7/merge").await.is_err());
    assert!(host.checks("main/../x").await.is_err());
    assert!(GitHub::new("https://api.github.com", "a/b", "c", String::new()).is_err());
}

/// How GitHub answers a request to open a pull request, and whether it opens it.
type Opening = Arc<Mutex<(u16, bool, Vec<Value>)>>;

async fn offers(answer: u16, opens: bool) -> (GitHub, Opening) {
    async fn listed(
        State(state): State<Opening>,
        Query(query): Query<HashMap<String, String>>,
    ) -> Json<Value> {
        assert_eq!(
            (&*query["head"], &*query["base"], &*query["state"]),
            ("harbor:work", "main", "open")
        );
        let open = state.lock().unwrap().1;
        Json(if open {
            json!([{"number": 9}])
        } else {
            json!([])
        })
    }
    async fn open(
        State(state): State<Opening>,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        let mut state = state.lock().unwrap();
        state.2.push(body);
        let status = StatusCode::from_u16(state.0).unwrap();
        // The next request finds it.
        state.1 |= state.0 == 201 || state.0 == 502;
        (status, Json(json!({"number": 9, "message": "no"})))
    }
    let state: Opening = Arc::new(Mutex::new((answer, opens, vec![])));
    let router = Router::new()
        .route("/repos/harbor/log/pulls", get(listed).post(open))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    (
        GitHub::new(&api, "harbor", "log", TOKEN.into()).unwrap(),
        state,
    )
}

#[tokio::test]
async fn a_pull_request_is_opened_once_even_if_the_answer_is_lost() {
    let dir = tempfile::tempdir().unwrap();
    let mut journal = Journal::open(&dir.path().join("outward")).unwrap();
    let offer = Offer {
        branch: "work",
        commit: HEAD,
        into: "main",
        title: "t",
        body: "b",
    };
    for (answer, already, asked) in [(201, false, 1), (502, false, 1), (201, true, 0)] {
        let (host, state) = offers(answer, already).await;
        for _ in 0..2 {
            let number = host.offer(&mut journal, "log", &offer).await.unwrap();
            assert_eq!(number, 9, "{answer} {already}");
        }
        assert_eq!(state.lock().unwrap().2.len(), asked, "{answer} {already}");
        assert!(journal.unsettled("log").is_empty());
    }
    let (host, _) = offers(422, false).await;
    assert!(host.offer(&mut journal, "log", &offer).await.is_err());
    assert!(journal.unsettled("log").is_empty(), "nothing was opened");
}
