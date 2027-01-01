// SPDX-License-Identifier: AGPL-3.0-only
//! A file larger than the memory it may take. One test alone in its process,
//! because it measures the process.
#![cfg(target_os = "linux")]
use futures_util::stream;
use psys_storage::large_files::{Bucket, CHUNK, LargeFiles};
use tokio::io::AsyncWriteExt as _;

const FILE: u64 = 500 << 20;
const MEMORY: u64 = 48 << 20;

/// The most memory that this process ever held, in bytes.
fn peak() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmHWM:")).unwrap();
    let kib: u64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    kib << 10
}

#[tokio::test]
async fn half_a_gigabyte_goes_in_and_out_in_little_memory() {
    let dir = tempfile::tempdir().unwrap();
    let store = LargeFiles::built_in(dir.path().to_owned());
    let before = peak();
    let pieces = (0..FILE / CHUNK as u64).map(|n| Ok::<_, ()>(vec![n as u8; CHUNK]));
    let added = store.add(Bucket::Files, &mut stream::iter(pieces)).await;
    let (sha256, size) = added.unwrap();
    assert_eq!(size, FILE);
    let mut out = tokio::fs::File::create(dir.path().join("out"))
        .await
        .unwrap();
    store
        .read_into(Bucket::Files, &sha256, size, &mut out)
        .await
        .unwrap();
    out.flush().await.unwrap();
    assert_eq!(out.metadata().await.unwrap().len(), FILE);
    let grown = peak() - before;
    assert!(grown < MEMORY, "{} MiB for 500 MiB", grown >> 20);
}
