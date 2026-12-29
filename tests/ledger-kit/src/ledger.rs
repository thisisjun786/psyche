// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    Result, error,
    input::{Fixture, Group},
};
use psyche_cognition::mind::engine::NAME;
use psyche_outlets::{
    At,
    commit::{Claim, Claimed, Commit, Committed, Record, RecordReader},
};
use std::{
    env,
    io::{BufRead, BufReader, Read, Write},
    os::unix::process::ExitStatusExt,
    process::{Command, Stdio},
    time::Duration,
};

#[cfg(not(feature = "postgres"))]
pub type Seat = psyche_runtime::drive::seat::FileSeat;
#[cfg(feature = "postgres")]
pub type Seat = psyche_seat_pg::PostgresSeat;

pub async fn open(interrupt: bool) -> Result<Seat> {
    let name = env::var("SEAT")?;
    #[cfg(not(feature = "postgres"))]
    {
        assert!(!interrupt);
        Ok(Seat::open(std::path::Path::new(&name)).map_err(error)?)
    }
    #[cfg(feature = "postgres")]
    {
        let mut config: tokio_postgres::Config = env::var("DATABASE_URL")?.parse()?;
        config.application_name(if interrupt {
            "ledger-interrupt"
        } else {
            "ledger-seat"
        });
        Ok(Seat::open(config, &name).await.map_err(error)?)
    }
}

async fn acquire(seat: &dyn Commit, g: &Group) -> Result<Claim> {
    let result = seat
        .claim(g.step.clone(), At(1), 0, 4)
        .await
        .map_err(error)?;
    match result {
        Claimed::Yours(c) => Ok(c),
        other => Err(format!("unexpected lease {other:?}").into()),
    }
}

async fn commit(seat: &dyn Commit, g: &Group, c: Claim) -> Result<()> {
    match seat.commit(c, g.records.clone()).await.map_err(error)? {
        Committed::Written(ids) => assert!(ids.into_iter().eq(g.first..=g.last())),
        other => return Err(format!("unexpected receipt {other:?}").into()),
    }
    Ok(())
}

pub async fn append(seat: &dyn Commit, g: &Group) -> Result<()> {
    commit(seat, g, acquire(seat, g).await?).await
}

pub async fn pending(seat: &dyn Commit, g: &Group) -> Result<()> {
    let c = acquire(seat, g).await?;
    println!("PENDING");
    std::io::stdout().flush()?;
    commit(seat, g, c).await?;
    println!("ACK");
    std::io::stdout().flush()?;
    std::future::pending().await
}

pub fn check(g: &Group, rows: &[Record]) {
    assert_eq!(rows.len(), g.records.len());
    for ((r, p), n) in rows.iter().zip(&g.records).zip(g.first..) {
        assert_eq!(r.engine, NAME);
        assert_eq!(r.owner, g.step.owner);
        assert_eq!(r.key, g.step.key);
        assert_eq!(r.seq, n);
        assert_eq!(&r.proposal, p);
    }
}

async fn crash(i: usize, g: &Group) -> Result<bool> {
    let mut child = Command::new(env::current_exe()?)
        .arg("pending")
        .arg(i.to_string())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut lines = BufReader::new(child.stdout.take().ok_or("stdout")?).lines();
    assert_eq!(lines.next().ok_or("writer failed")??, "PENDING");
    let mut bytes = [0; 2];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    // Sample both in-flight writes and the interval just after acknowledgement.
    let delay = u64::from(u16::from_ne_bytes(bytes)) % 20_000
        + if i.is_multiple_of(4) { 300_000 } else { 0 };
    std::thread::sleep(Duration::from_micros(delay));
    child.kill()?;
    assert_eq!(child.wait()?.signal(), Some(9));
    let ack = lines.next().transpose()?;
    assert!(ack.is_none() || ack.as_deref() == Some("ACK"));
    let reopened = open(false).await?;
    // Serialize with any transaction still completing after the socket closed.
    reopened.start(NAME).await.map_err(error)?;
    let seen = reopened
        .done(NAME, &g.step.owner, g.first - 1, 2)
        .await
        .map_err(error)?;
    let actual = reopened
        .read(NAME, &g.step.owner, g.first - 1, g.records.len() + 1)
        .await
        .map_err(error)?;
    if seen.is_empty() {
        assert!(actual.is_empty() && ack.is_none());
    } else {
        assert_eq!(seen, [(g.last(), g.step.key.clone())]);
        check(g, &actual);
    }
    println!(
        "WRITER {i} signal=9 delay_us={delay} ack={} committed={}",
        ack.is_some(),
        !seen.is_empty()
    );
    Ok(!seen.is_empty())
}

pub async fn load(seat: &dyn Commit, f: &Fixture, phase: &str) -> Result<()> {
    let kill = phase == "writer";
    let mut control = if phase == "server" && cfg!(feature = "postgres") {
        Some(crate::follow::Control::open()?)
    } else {
        None
    };
    seat.start(NAME).await.map_err(error)?;
    assert!(f.groups.len() >= 100);
    let mut count = 0;
    for (i, g) in f.groups.iter().enumerate() {
        if (kill || control.is_some()) && i == count * f.groups.len() / 100 {
            count += 1;
            if let Some(driver) = &mut control {
                let pending = open(true).await?;
                let lease = acquire(&pending, g).await?;
                driver.request(count)?;
                assert!(pending.commit(lease, g.records.clone()).await.is_err());
                driver.ready(count)?;
                let recovered = open(false).await?;
                let owner = &g.step.owner;
                assert!(
                    recovered
                        .done(NAME, owner, g.first - 1, 1)
                        .await
                        .map_err(error)?
                        .is_empty()
                );
                assert!(
                    recovered
                        .read(NAME, owner, g.first - 1, 1)
                        .await
                        .map_err(error)?
                        .is_empty()
                );
                if let Some(prev) = i.checked_sub(1).map(|j| &f.groups[j]) {
                    let rows = recovered
                        .read(
                            NAME,
                            &prev.step.owner,
                            prev.first - 1,
                            prev.records.len() + 1,
                        )
                        .await
                        .map_err(error)?;
                    check(prev, &rows);
                }
                println!(
                    "SERVER {count} previous={} pending={}",
                    g.first - 1,
                    g.last()
                );
            } else if crash(i, g).await? {
                continue;
            }
        }
        append(seat, g).await?;
        println!("ACK {i} {}", g.last());
    }
    if kill || control.is_some() {
        assert_eq!(count, 100)
    }
    if let Some(mut driver) = control {
        driver.done()?;
    }
    println!(
        "COMMITTED groups={} records={} claims={}",
        f.groups.len(),
        f.groups.last().ok_or("empty")?.last(),
        f.ids.len()
    );
    Ok(())
}
