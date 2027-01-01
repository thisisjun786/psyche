// SPDX-License-Identifier: AGPL-3.0-only
//! As much of S3 as the large-file store uses, checksums included.
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use psys_storage::large_files::{Address, LargeFiles};
use sha2::Digest as _;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::SystemTime,
};

#[derive(Clone)]
pub struct Kept {
    pub bytes: Bytes,
    pub modified: SystemTime,
}

pub type Objects = Arc<Mutex<BTreeMap<String, Kept>>>;

async fn read(
    State(objects): State<Objects>,
    Path(key): Path<String>,
    asked: HeaderMap,
) -> Response {
    let Some(kept) = objects.lock().unwrap().get(&key).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // The checksum is of what was sent, and not of what a disk made of it.
    let sum: Vec<u8> = (0..32)
        .map(|at| u8::from_str_radix(&key[at * 2..at * 2 + 2], 16).unwrap())
        .collect();
    let since = kept.modified.duration_since(SystemTime::UNIX_EPOCH);
    let modified = i64::try_from(since.unwrap().as_secs()).unwrap();
    let modified = chrono::DateTime::from_timestamp(modified, 0).unwrap();
    let size = kept.bytes.len();
    let range = asked.get("range").map(|range| {
        let range = range.to_str().unwrap().strip_prefix("bytes=").unwrap();
        let (first, last) = range.split_once('-').unwrap();
        let first: usize = first.parse().unwrap();
        first..last.parse::<usize>().map_or(size, |last| last + 1)
    });
    if let Some(range) = range {
        let place = format!("bytes {}-{}/{size}", range.start, range.end - 1);
        let headers = [("content-range", place)];
        return (
            StatusCode::PARTIAL_CONTENT,
            headers,
            kept.bytes.slice(range),
        )
            .into_response();
    }
    let headers = [
        (
            "last-modified",
            modified.to_rfc2822().replace("+0000", "GMT"),
        ),
        ("x-amz-checksum-sha256", STANDARD.encode(sum)),
        ("content-length", kept.bytes.len().to_string()),
    ];
    (headers, kept.bytes).into_response()
}

async fn write(
    State(objects): State<Objects>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> StatusCode {
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return StatusCode::BAD_REQUEST;
    };
    let sum = STANDARD.encode(sha2::Sha256::digest(&bytes));
    if headers.get("x-amz-checksum-sha256").unwrap() != sum.as_str() {
        return StatusCode::BAD_REQUEST;
    }
    let modified = SystemTime::now();
    let kept = Kept { bytes, modified };
    objects.lock().unwrap().insert(key, kept);
    StatusCode::OK
}

async fn delete(State(objects): State<Objects>, Path(key): Path<String>) -> StatusCode {
    objects.lock().unwrap().remove(&key);
    StatusCode::NO_CONTENT
}

async fn list(State(objects): State<Objects>) -> String {
    let objects = objects.lock().unwrap();
    let rows = objects.iter().map(|(key, kept)| {
        let since = kept.modified.duration_since(SystemTime::UNIX_EPOCH);
        let modified = i64::try_from(since.unwrap().as_secs()).unwrap();
        let modified = chrono::DateTime::from_timestamp(modified, 0).unwrap();
        let (size, modified) = (kept.bytes.len(), modified.to_rfc3339());
        format!("<Contents><Key>{key}</Key><LastModified>{modified}</LastModified><Size>{size}</Size></Contents>")
    });
    rows.collect()
}

/// The address of an empty bucket, and what it holds.
pub async fn serve() -> (String, Objects) {
    let objects = Objects::default();
    let empty = Objects::default();
    let routes = |name: &str| {
        Router::new().route(&format!("/{name}"), get(list)).route(
            &format!("/{name}/{{key}}"),
            get(read).put(write).delete(delete),
        )
    };
    let router = routes("files")
        .with_state(objects.clone())
        .merge(routes("files-brain").with_state(empty));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/files", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    (base, objects)
}

pub async fn bucket() -> (LargeFiles, Objects) {
    let (base, objects) = serve().await;
    let address = Address::parse(&base).unwrap();
    let store = LargeFiles::new(address, "us-east-1", "id".into(), "secret".into());
    (store, objects)
}
