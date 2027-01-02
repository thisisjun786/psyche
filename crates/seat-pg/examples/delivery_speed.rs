// SPDX-License-Identifier: AGPL-3.0-only
//! How long one delivery takes when many went out before it.
//!
//! `cargo run --release -p psys-ledger-pg --example delivery_speed [deliveries before it]...`
//!
//! Each delivery goes the whole way: its row in a [`FileStore`], its attempt in the
//! recovery ledger, a messenger that answers at once, and both records of the end. All
//! files are synced as in production, so the disk of this computer is part of the result.
//! Set `TMPDIR` to measure another disk.
use psys_backend::{
    channel::{Channels, Outbound, Place, Sends},
    delivery::{Deliveries, Found, Receipt, Sent, State},
    store::{Change, FileStore, Row, RowError, Store},
};
use psys_ledger_pg::LedgerAttempts;
use psys_outlets::{BoxFuture, delivery::Attempts, rows::sha256};
use psys_storage::recovery::{Checkpoint, Ledger};
use psys_types::At;
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

const ROUNDS: u32 = 40;
const NOW: At = At(1_000);

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Kept(FileStore, LedgerAttempts);

impl Store for Kept {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Option<Row>, RowError>> {
        self.0.get(key)
    }
    fn scan<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Vec<(String, Row)>, RowError>> {
        self.0.scan(prefix)
    }
    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, std::result::Result<(), RowError>> {
        self.0.commit(changes)
    }
    fn durable(&self) -> bool {
        true
    }
    fn attempts(&self) -> Option<&dyn Attempts> {
        Some(&self.1)
    }
}

#[derive(Default)]
struct Post(AtomicU32);

impl Sends for Post {
    fn name(&self) -> &str {
        "post"
    }
    fn send<'a>(&'a self, id: &'a str, _: &'a Outbound) -> BoxFuture<'a, Sent> {
        self.0.fetch_add(1, Ordering::Relaxed);
        let message = id.into();
        Box::pin(async { Sent::Delivered(Receipt { message, at_ms: 1 }) })
    }
    fn look_up<'a>(&'a self, _: &'a str, _: &'a Outbound) -> BoxFuture<'a, Found> {
        Box::pin(async { Found::Unknown })
    }
}

/// A ledger in which `count` deliveries began and arrived, written at once.
fn history(folder: &Path, count: u32) -> Result<Ledger> {
    let empty = Ledger::create(folder)?.checkpoint()?;
    let path = folder.join("recovery.log");
    let mut file = BufWriter::new(File::options().append(true).open(path)?);
    let mut head = empty.head.to_string();
    for n in 0..count {
        let key = sha256(format!("earlier-{n}").as_bytes());
        for end in ["dispatching", "delivered\t706f7374"] {
            let event = format!("attempt\t1\t{key}\t1\t{end}");
            head = sha256(format!("{head}\t{event}").as_bytes());
            writeln!(file, "{head}\t{event}")?;
        }
    }
    file.into_inner()?.sync_all()?;
    let head = head.parse::<psys_storage::large_files::Sha256>()?;
    fs::write(folder.join("recovery.head"), head.0)?;
    let ledger = empty.ledger;
    Ok(Ledger::open(folder, Checkpoint { ledger, head })?)
}

async fn measure(before: u32) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let opening = Instant::now();
    let ledger = history(dir.path(), before)?;
    let opening = opening.elapsed();
    let rows = FileStore::open(&dir.path().join("rows"))?;
    let store = Kept(rows, LedgerAttempts::new(ledger, "speed"));
    let post = Arc::new(Post::default());
    let mut channels = Channels::default();
    channels.add_sender(post.clone())?;
    let place = Place {
        channel: "post".into(),
        room: "harbour".into(),
        topic: None,
    };
    let message = Outbound::text(place, "The tide turns at six.");
    let mut took = Vec::new();
    for n in 0..ROUNDS {
        let id = format!("new-{n}");
        let start = Instant::now();
        Deliveries::new(&store).enqueue(&id, &message, NOW).await?;
        let sent = channels.deliver(&store, &id, &|| NOW).await?;
        took.push(start.elapsed());
        assert!(matches!(sent.state, State::Delivered(_)), "{sent:?}");
    }
    assert_eq!(post.0.load(Ordering::Relaxed), ROUNDS);
    took.sort_unstable();
    let ms = |time: Duration| time.as_secs_f64() * 1_000.0;
    let total: Duration = took.iter().sum();
    println!(
        "{before:>7} before: median {:>8.2} ms, slowest {:>8.2} ms, {:>7.1} per second, {ROUNDS} arrived, set up in {:.0} ms",
        ms(took[took.len() / 2]),
        ms(took[took.len() - 1]),
        f64::from(ROUNDS) / total.as_secs_f64(),
        ms(opening),
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let asked: std::result::Result<Vec<u32>, _> =
        std::env::args().skip(1).map(|n| n.parse()).collect();
    let mut asked = asked?;
    if asked.is_empty() {
        asked = vec![0, 1_000, 10_000, 50_000];
    }
    for before in asked {
        measure(before).await?;
    }
    Ok(())
}
