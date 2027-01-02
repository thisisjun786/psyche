// SPDX-License-Identifier: AGPL-3.0-only
//! One contract for the built-in folder and an S3-compatible store, the signed
//! addresses of the built-in one, and the input cache of a worker.
#[path = "common/s3.rs"]
mod s3;

use futures_util::stream;
use psys_storage::large_files::{
    Bucket, CHUNK, LargeFiles, Sha256, StoreError, TakeError,
    input::{Input, InputCache, InputError, Want},
    transfer::{Object, Transfers},
};
use reqwest::{StatusCode, header};
use sha2::Digest as _;
use std::{fs, path::Path, sync::Arc};

fn film(seed: u8, size: usize) -> Vec<u8> {
    (0..size).map(|at| (at / 7) as u8 ^ seed).collect()
}

fn sha_of(bytes: &[u8]) -> Sha256 {
    Sha256(sha2::Sha256::digest(bytes).into())
}

fn parts(bytes: &[u8]) -> impl futures_util::Stream<Item = Result<Vec<u8>, ()>> + Unpin {
    let parts: Vec<_> = bytes.chunks(10_000).map(|part| Ok(part.to_vec())).collect();
    stream::iter(parts)
}

async fn read(store: &LargeFiles, sha256: &Sha256, size: u64) -> Result<Vec<u8>, StoreError> {
    let mut reading = store.open(Bucket::Files, sha256, size).await?;
    let mut bytes = Vec::new();
    while let Some(piece) = reading.next().await? {
        bytes.extend(piece);
    }
    Ok(bytes)
}

/// The same steps for either store. `damage` changes one stored object.
async fn contract(store: LargeFiles, damage: impl Fn(&Sha256, Option<Vec<u8>>)) {
    for size in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 300_000] {
        let bytes = film(1, size);
        let (sha256, size) = store.add(Bucket::Files, &mut parts(&bytes)).await.unwrap();
        assert_eq!((sha256, size), (sha_of(&bytes), bytes.len() as u64));
        assert!(store.holds(Bucket::Files, &sha256, size).await.unwrap());
        let now = std::time::UNIX_EPOCH
            .elapsed()
            .unwrap()
            .as_secs()
            .cast_signed();
        let modified = store.modified(Bucket::Files, &sha256).await.unwrap();
        assert!(modified.is_some_and(|at| (now - 60..=now + 1).contains(&at)));
        assert_eq!(read(&store, &sha256, size).await.unwrap(), bytes);
        // The same content again is the same object.
        let again = store.add(Bucket::Files, &mut parts(&bytes)).await.unwrap();
        assert_eq!(again, (sha256, size));
    }
    assert_eq!(store.list(Bucket::Files).await.unwrap().len(), 6);

    // A sender that stops leaves nothing, and sending again finishes.
    let bytes = film(2, 200_000);
    let (sha256, size) = (sha_of(&bytes), bytes.len() as u64);
    let cut: Vec<Result<Vec<u8>, ()>> = vec![Ok(bytes[..100_000].to_vec()), Err(())];
    let stopped = store.add(Bucket::Files, &mut stream::iter(cut)).await;
    assert!(matches!(stopped, Err(TakeError::Interrupted)));
    assert!(!store.holds(Bucket::Files, &sha256, size).await.unwrap());
    let missing = read(&store, &sha256, size).await;
    assert!(matches!(missing, Err(StoreError::Missing(_))));
    store.add(Bucket::Files, &mut parts(&bytes)).await.unwrap();
    assert_eq!(read(&store, &sha256, size).await.unwrap(), bytes);

    // Damage never passes for the original, whatever its form.
    let mut flipped = bytes.clone();
    flipped[150_000] ^= 1;
    for (kept, what) in [
        (Some(flipped), "one bit"),
        (Some(bytes[..199_999].to_vec()), "a short one"),
        (Some([&bytes[..], b"!"].concat()), "a long one"),
        (None, "nothing"),
    ] {
        damage(&sha256, kept);
        assert!(read(&store, &sha256, size).await.is_err(), "{what}");
    }
    store.add(Bucket::Files, &mut parts(&bytes)).await.unwrap();
    assert_eq!(read(&store, &sha256, size).await.unwrap(), bytes);

    let (other, _bucket) = s3::bucket().await;
    assert_eq!(store.copy_missing(&other).await.unwrap(), 7);
    assert_eq!(store.copy_missing(&other).await.unwrap(), 0);
    assert_eq!(read(&other, &sha256, size).await.unwrap(), bytes);
    store
        .delete(Bucket::Files, &sha256.to_string())
        .await
        .unwrap();
    assert!(!store.holds(Bucket::Files, &sha256, size).await.unwrap());
}

#[tokio::test]
async fn the_built_in_folder_keeps_the_contract() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    contract(LargeFiles::built_in(root.clone()), move |sha256, kept| {
        let path = root.join("files").join(sha256.to_string());
        match kept {
            Some(bytes) => fs::write(path, bytes).unwrap(),
            None => fs::remove_file(path).unwrap(),
        }
    })
    .await;
}

#[tokio::test]
async fn an_s3_store_keeps_the_same_contract() {
    let (store, objects) = s3::bucket().await;
    contract(store, move |sha256, kept| {
        let mut objects = objects.lock().unwrap();
        match kept {
            Some(bytes) => objects.get_mut(&sha256.to_string()).unwrap().bytes = bytes.into(),
            None => drop(objects.remove(&sha256.to_string())),
        }
    })
    .await;
}

async fn served(root: &Path) -> (Arc<LargeFiles>, Arc<Transfers>) {
    let files = Arc::new(LargeFiles::built_in(root.to_owned()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/large/", listener.local_addr().unwrap());
    let base = base.parse().unwrap();
    let transfers = Arc::new(Transfers::new(Arc::clone(&files), base, [7; 32]));
    let app = axum::Router::new().nest("/large", Arc::clone(&transfers).router());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (files, transfers)
}

#[tokio::test]
async fn a_signed_address_moves_one_object_in_one_direction() {
    let dir = tempfile::tempdir().unwrap();
    let (files, transfers) = served(dir.path()).await;
    let http = psys_storage::http_client::new();
    let bytes = film(3, 200_000);
    let object = Object {
        bucket: Bucket::Files,
        sha256: sha_of(&bytes),
        size: bytes.len() as u64,
        mime: "text/html; charset=utf-8",
    };
    let (up, down) = (transfers.upload(&object), transfers.download(&object));
    let put = async |url: &url::Url, bytes: &[u8]| {
        let sent = http.put(url.clone()).body(bytes.to_vec()).send().await;
        sent.unwrap().status()
    };
    let get = async |url: &url::Url| http.get(url.clone()).send().await.unwrap();

    assert_eq!(get(&down.url).await.status(), StatusCode::NOT_FOUND);
    // Neither address stands for the other, for other bytes or for another name.
    // The address alone decides that. The server does not read on, so a long
    // body could still be on its way when the connection ends.
    assert_eq!(put(&down.url, b"film").await, StatusCode::FORBIDDEN);
    assert_eq!(get(&up.url).await.status(), StatusCode::FORBIDDEN);
    for (from, to) in [
        ("size=200000", "size=200001"),
        ("until=", "until=9"),
        ("mime=text", "mime=test"),
        ("signature=", "signature=A"),
        ("/files/", "/brain/"),
    ] {
        let changed = up.url.as_str().replacen(from, to, 1).parse().unwrap();
        assert_ne!(up.url, changed);
        assert_eq!(put(&changed, b"film").await, StatusCode::FORBIDDEN, "{to}");
    }
    let wrong = film(4, bytes.len());
    for other in [&wrong[..], &bytes[..199_999], &[&bytes[..], b"!"].concat()] {
        assert_eq!(put(&up.url, other).await, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(get(&down.url).await.status(), StatusCode::NOT_FOUND);
    }
    assert_eq!(fs::read_dir(dir.path().join("partial")).unwrap().count(), 0);
    assert_eq!(put(&up.url, &bytes).await, StatusCode::CREATED);
    assert!(
        files
            .holds(object.bucket, &object.sha256, object.size)
            .await
            .unwrap()
    );

    let whole = get(&down.url).await;
    assert_eq!(whole.status(), StatusCode::OK);
    let is = |name: header::HeaderName, value: &str| {
        assert_eq!(whole.headers()[&name], value, "{name}");
    };
    is(header::CONTENT_TYPE, object.mime);
    is(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    is(
        header::CONTENT_SECURITY_POLICY,
        "sandbox; default-src 'none'",
    );
    is(header::ACCEPT_RANGES, "bytes");
    is(header::CONTENT_LENGTH, "200000");
    let tag = whole.headers()[header::ETAG].clone();
    assert_eq!(whole.bytes().await.unwrap(), bytes);

    let ranged = async |range: &str, tag: Option<&str>| {
        let mut request = http.get(down.url.clone()).header(header::RANGE, range);
        if let Some(tag) = tag {
            request = request.header(header::IF_RANGE, tag);
        }
        request.send().await.unwrap()
    };
    for (range, from, to) in [
        ("bytes=0-0", 0, 1),
        ("bytes=65000-140000", 65_000, 140_001),
        ("bytes=199990-", 199_990, 200_000),
        ("bytes=-5", 199_995, 200_000),
    ] {
        let part = ranged(range, Some(tag.to_str().unwrap())).await;
        assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
        let place = format!("bytes {from}-{}/200000", to - 1);
        assert_eq!(part.headers()[header::CONTENT_RANGE], place);
        assert_eq!(part.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(part.bytes().await.unwrap(), bytes[from..to]);
    }
    let outside = ranged("bytes=200000-", None).await;
    assert_eq!(outside.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(outside.headers()[header::CONTENT_RANGE], "bytes */200000");
    let changed = ranged("bytes=0-9", Some("\"other\"")).await;
    assert_eq!(changed.status(), StatusCode::OK);
    let head = http.head(down.url.clone()).send().await.unwrap();
    assert_eq!(head.headers()[header::CONTENT_LENGTH], "200000");

    // A damaged object breaks the download off instead of completing it. That can come before the
    // head of the answer is out, so the request itself may be what fails.
    let path = dir.path().join("files").join(object.sha256.to_string());
    fs::write(&path, &wrong).unwrap();
    // Its size is right, and no part of it goes out either.
    for range in ["bytes=0-", "bytes=0-0", "bytes=-5"] {
        let part = ranged(range, None).await;
        assert_eq!(part.status(), StatusCode::INTERNAL_SERVER_ERROR, "{range}");
    }
    let broken = match http.get(down.url.clone()).send().await {
        Ok(answer) => answer.bytes().await.is_err(),
        Err(_) => true,
    };
    assert!(broken);
    // Nothing remembers the damage once the file is right again.
    fs::write(&path, &bytes).unwrap();
    let part = ranged("bytes=3-9", None).await;
    assert_eq!(part.bytes().await.unwrap(), bytes[3..10]);
    fs::write(&path, b"short").unwrap();
    assert!(get(&down.url).await.status().is_server_error());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cleanup_goes_on_when_uploads_vanish_under_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(LargeFiles::built_in(dir.path().to_owned()));
    let partial = dir.path().join("partial");
    fs::create_dir(&partial).unwrap();
    let days = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 24 * 3600);
    for round in 0..5 {
        for name in 0..1_000 {
            let file = fs::File::create(partial.join(name.to_string())).unwrap();
            file.set_modified(days).unwrap();
        }
        fs::write(partial.join("running"), b"film").unwrap();
        // Each removes what the others have listed.
        let clearing: Vec<_> = (0..4)
            .map(|_| {
                let store = Arc::clone(&store);
                tokio::spawn(async move { store.clear_abandoned().await })
            })
            .collect();
        for one in clearing {
            let cleared = one.await.unwrap();
            assert!(cleared.is_ok(), "{round}: {cleared:?}");
        }
        let left: Vec<_> = fs::read_dir(&partial).unwrap().collect();
        assert_eq!(left.len(), 1, "{round}");
    }
}

#[tokio::test]
async fn the_same_calls_sign_for_an_external_store() {
    let (store, _objects) = s3::bucket().await;
    let base = "http://127.0.0.1:1/unused".parse().unwrap();
    let transfers = Transfers::new(Arc::new(store), base, [7; 32]);
    let http = psys_storage::http_client::new();
    let bytes = film(5, 90_000);
    let object = Object {
        bucket: Bucket::Files,
        sha256: sha_of(&bytes),
        size: bytes.len() as u64,
        mime: "video/mp4",
    };
    let up = transfers.upload(&object);
    let mut request = http.put(up.url).body(bytes.clone());
    for (name, value) in up.headers {
        request = request.header(name, value);
    }
    assert!(request.send().await.unwrap().status().is_success());
    let down = http.get(transfers.download(&object).url).send().await;
    assert_eq!(down.unwrap().bytes().await.unwrap(), bytes);
}

struct Node {
    dir: tempfile::TempDir,
    store: LargeFiles,
}

impl Node {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = LargeFiles::built_in(dir.path().join("store"));
        Self { dir, store }
    }

    fn cache(&self, limit: u64) -> InputCache {
        InputCache::open(self.dir.path().join("inputs"), limit).unwrap()
    }

    async fn add(&self, seed: u8, size: usize) -> (Sha256, u64, Vec<u8>) {
        let bytes = film(seed, size);
        let added = self.store.add(Bucket::Files, &mut parts(&bytes)).await;
        let (sha256, size) = added.unwrap();
        (sha256, size, bytes)
    }

    fn staged(&self) -> Vec<String> {
        let entries = fs::read_dir(self.dir.path().join("inputs")).unwrap();
        let names = entries.map(|e| e.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.collect();
        names.sort();
        names
    }
}

fn names(hashes: &[Sha256]) -> Vec<String> {
    let mut names: Vec<_> = hashes.iter().map(ToString::to_string).collect();
    names.sort();
    names
}

#[tokio::test]
async fn the_least_recently_used_input_makes_room_and_one_in_use_never_does() {
    let node = Node::new();
    let cache = node.cache(250);
    let (a, a_size, a_bytes) = node.add(1, 100).await;
    let (b, b_size, _) = node.add(2, 100).await;
    let (c, c_size, _) = node.add(3, 100).await;
    let stage =
        async |sha256: &Sha256, size| cache.stage(&node.store, Bucket::Files, sha256, size).await;
    drop(stage(&a, a_size).await.unwrap());
    drop(stage(&b, b_size).await.unwrap());
    // `a` was used last, so `b` goes.
    let used = stage(&a, a_size).await.unwrap();
    drop(stage(&c, c_size).await.unwrap());
    assert_eq!(node.staged(), names(&[a, c]));
    // Only `c` can go now, and that is enough for `b`, but not for both.
    let also = stage(&b, b_size).await.unwrap();
    assert_eq!(node.staged(), names(&[a, b]));
    let full = stage(&c, c_size).await;
    assert!(matches!(full, Err(InputError::Full(sha256)) if sha256 == c));
    assert_eq!(fs::read(used.path()).unwrap(), a_bytes);
    // A stream needs no room.
    let take = cache.take(&node.store, Bucket::Files, &c, c_size, Want::Stream);
    let Input::Stream(mut streamed) = take.await.unwrap() else {
        panic!("a stream")
    };
    assert_eq!(streamed.next().await.unwrap().unwrap().len(), 100);
    drop((used, also));
    drop(stage(&c, c_size).await.unwrap());
    assert_eq!(node.staged().len(), 2);
    let (large, size, _) = node.add(4, 251).await;
    assert!(matches!(
        stage(&large, size).await,
        Err(InputError::Full(_))
    ));
    assert_eq!(node.staged().len(), 2, "what cannot fit drives nothing out");
}

#[tokio::test]
async fn jobs_that_ask_together_share_one_download_and_a_failed_one_leaves_nothing() {
    let (store, objects) = s3::bucket().await;
    let node = Node {
        store,
        ..Node::new()
    };
    let cache = node.cache(1 << 20);
    let (sha256, size, bytes) = node.add(1, 200_000).await;
    let asked = (0..8).map(|_| cache.stage(&node.store, Bucket::Files, &sha256, size));
    let staged = futures_util::future::join_all(asked).await;
    for staged in &staged {
        assert_eq!(fs::read(staged.as_ref().unwrap().path()).unwrap(), bytes);
    }
    assert_eq!(node.staged(), names(&[sha256]));
    // From here on the store is not asked again.
    objects.lock().unwrap().clear();
    let again = cache.stage(&node.store, Bucket::Files, &sha256, size).await;
    assert!(again.is_ok());

    let (gone, size) = (sha_of(b"gone"), 4);
    let missing = cache.stage(&node.store, Bucket::Files, &gone, size).await;
    assert!(matches!(
        missing,
        Err(InputError::Bytes(StoreError::Missing(_)))
    ));
    assert_eq!(node.staged(), names(&[sha256]));
}

#[tokio::test]
async fn a_restarted_node_finds_its_inputs_and_replaces_a_damaged_one() {
    let node = Node::new();
    let (a, a_size, a_bytes) = node.add(1, 100).await;
    let (b, b_size, b_bytes) = node.add(2, 100).await;
    let stage = async |cache: &InputCache, sha256: &Sha256, size| {
        let staged = cache.stage(&node.store, Bucket::Files, sha256, size).await;
        staged.unwrap().path()
    };
    let cache = node.cache(1000);
    let path = stage(&cache, &a, a_size).await;
    stage(&cache, &b, b_size).await;
    drop(cache);
    fs::write(node.dir.path().join("inputs/half"), b"half").unwrap();
    // Same size, other bytes.
    fs::remove_file(&path).unwrap();
    fs::write(&path, film(9, 100)).unwrap();
    let cache = node.cache(1000);
    assert_eq!(node.staged(), names(&[a, b]));
    assert_eq!(fs::read(stage(&cache, &a, a_size).await).unwrap(), a_bytes);
    node.store
        .delete(Bucket::Files, &b.to_string())
        .await
        .unwrap();
    assert_eq!(fs::read(stage(&cache, &b, b_size).await).unwrap(), b_bytes);
    drop(cache);
    // A smaller limit applies at once.
    drop(node.cache(150));
    assert_eq!(node.staged(), names(&[b]));
}
