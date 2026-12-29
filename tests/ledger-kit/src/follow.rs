// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    Result, error,
    input::{Fixture, LINE, Line},
    ledger::{self, Seat},
};
use deadpool_postgres::{Manager, Pool};
use psyche_cognition::mind::{
    claim::Ref,
    engine::{NAME, kind},
    ports::{Batch, Mark, View},
};
use psyche_outlets::{
    Owner,
    commit::{Commit, Record, RecordReader},
};
use psyche_recall_pg::PgView;
use std::{
    env,
    fs::File,
    io::{BufRead, BufReader, Write},
    time::Duration,
};
use tokio_postgres::{Config, NoTls};

pub async fn connect(paused: bool) -> Result<PgView> {
    let mut cfg: Config = env::var("DATABASE_URL")?.parse()?;
    cfg.connect_timeout(Duration::from_secs(10))
        .application_name(if paused {
            "ledger-interrupt"
        } else {
            "ledger-follow"
        });
    let pool = Pool::builder(Manager::new(cfg, NoTls))
        .max_size(2)
        .build()?;
    Ok(PgView::new(pool, 384).await.map_err(error)?)
}

fn batch(rows: &[Record], fixture: &Fixture) -> Result<Batch> {
    let mut b = Batch::default();
    for row in rows {
        let body = &row.proposal.body.0;
        b.upto.record = row.seq;
        match row.proposal.kind.as_str() {
            LINE => {
                let l: Line = serde_json::from_str(body)?;
                let said = l.said(row.owner.person())?;
                b.said.push((said, vec![]));
            }
            kind::CLAIM => {
                let vector = match fixture.ids.get(&row.seq) {
                    Some(id) => fixture.vectors[usize::try_from(*id)?].clone(),
                    None => Vec::new(),
                };
                b.claims
                    .push((row.seq, serde_json::from_str(body)?, vector));
            }
            kind::VERDICT => b.verdicts.push((row.seq, serde_json::from_str(body)?)),
            _ => return Err("unexpected record kind".into()),
        }
    }
    Ok(b)
}

// Query the same public accessors before retry and after replay.
async fn verify(view: &dyn View, o: &Owner, b: &Batch, present: bool) -> Result<()> {
    let refs: Vec<_> = b.said.iter().map(|(l, _)| l.source.clone()).collect();
    if !refs.is_empty() {
        let mut lines = view.lines(o, &refs, 0).await.map_err(error)?;
        lines.sort_by_key(|l| l.place);
        assert_eq!(lines.len(), if present { refs.len() } else { 0 });
        for (actual, (expected, _)) in lines.iter().zip(&b.said) {
            assert_eq!(actual, expected)
        }
    }
    let ids: Vec<_> = b.claims.iter().map(|(n, _, _)| *n).collect();
    if !ids.is_empty() {
        let claims = view.claims(o, &ids).await.map_err(error)?;
        assert_eq!(claims.len(), if present { ids.len() } else { 0 });
        for (actual, (seq, expected, _)) in claims.iter().zip(&b.claims) {
            assert_eq!(actual.seq, *seq);
            if actual.claim.evidence != expected.evidence {
                // The public view does not guarantee citation order. Retain duplicates and ranges.
                let mut left = actual.claim.clone();
                let mut right = expected.clone();
                for claim in [&mut left, &mut right] {
                    claim
                        .evidence
                        .sort_by_key(|q| (q.line.clone(), q.start, q.end));
                }
                assert_eq!(left, right);
                println!("CITATION_ORDER {seq}");
            } else {
                assert_eq!(&actual.claim, expected);
            }
        }
    }
    if !b.verdicts.is_empty() {
        let ends = b
            .verdicts
            .iter()
            .map(|(_, v)| crate::input::seq(&v.later))
            .collect::<Result<Vec<_>>>()?;
        let rows = view.verdicts(o, &ends).await.map_err(error)?;
        let start = b.verdicts[0].0;
        let actual: Vec<_> = rows
            .into_iter()
            .filter(|(n, _)| *n >= start && *n <= b.upto.record)
            .collect();
        if present {
            assert_eq!(actual, b.verdicts)
        } else {
            assert!(actual.is_empty())
        }
    }
    Ok(())
}

pub struct Control {
    requests: File,
    replies: BufReader<File>,
}
impl Control {
    pub fn open() -> Result<Self> {
        Ok(Self {
            requests: File::create(env::var("REQUEST")?)?,
            replies: BufReader::new(File::open(env::var("REPLY")?)?),
        })
    }
    pub fn done(&mut self) -> Result<()> {
        writeln!(self.requests, "done 100")?;
        Ok(())
    }
    pub fn request(&mut self, n: usize) -> Result<()> {
        writeln!(self.requests, "kill {n}")?;
        Ok(())
    }
    pub fn ready(&mut self, n: usize) -> Result<()> {
        let mut reply = String::new();
        self.replies.read_line(&mut reply)?;
        assert_eq!(reply.trim(), format!("ready {n}"));
        Ok(())
    }
    async fn interrupt(&mut self, owner: &Owner, b: &Batch, n: usize) -> Result<PgView> {
        let pending = connect(true).await?;
        self.request(n)?;
        assert!(
            pending.apply(owner, b).await.is_err(),
            "transaction did not crash"
        );
        self.ready(n)?;
        connect(false).await
    }
}

async fn records(seat: &dyn Commit, o: &Owner, f: &Fixture, replay: bool) -> Result<Vec<Record>> {
    let groups: Vec<_> = f.groups.iter().filter(|g| g.step.owner == *o).collect();
    let receipts = seat.done(NAME, o, 0, usize::MAX).await.map_err(error)?;
    assert!(
        receipts.iter().eq(groups
            .iter()
            .map(|g| (g.last(), g.step.key.clone()))
            .collect::<Vec<_>>()
            .iter())
    );
    let rows = seat.read(NAME, o, 0, usize::MAX).await.map_err(error)?;
    if !replay {
        let mut offset = 0;
        for g in groups {
            let end = offset + g.records.len();
            ledger::check(g, &rows[offset..end]);
            offset = end;
        }
        assert_eq!(rows.len(), offset);
    }
    Ok(rows)
}

pub async fn apply(seat: &Seat, f: &Fixture, phase: &str) -> Result<PgView> {
    let mut view = connect(false).await?;
    let replay = phase == "rebuild";
    let mut control = if phase == "server" && !cfg!(feature = "postgres") {
        Some(Control::open()?)
    } else {
        None
    };
    let mut interrupted = 0;
    let owners = f.owners();
    let mut loaded = Vec::new();
    let mut cursors = Vec::new();
    for o in &owners {
        let mut previous = Mark::default();
        assert_eq!(view.mark(o).await.map_err(error)?, previous);
        let rows = records(seat, o, f, replay).await?;
        for chunk in rows.chunks(96) {
            let b = batch(chunk, f)?;
            if let Some(ref mut driver) = control
                && interrupted < 100
            {
                interrupted += 1;
                view = driver.interrupt(o, &b, interrupted).await?;
                assert_eq!(view.mark(o).await.map_err(error)?, previous);
                verify(&view, o, &b, false).await?;
                if let Some((prior_owner, prior)) = loaded.last() {
                    verify(&view, prior_owner, prior, true).await?;
                }
                println!(
                    "SERVER {interrupted} previous={} pending={}",
                    previous.record, b.upto.record
                );
            }
            view.apply(o, &b).await.map_err(error)?;
            view.apply(o, &b).await.map_err(error)?;
            assert_eq!(view.mark(o).await.map_err(error)?, b.upto);
            if !replay {
                verify(&view, o, &b, true).await?;
            }
            previous = b.upto;
            loaded.push((o.clone(), b));
        }
        cursors.push(previous.record);
    }
    if let Some(mut driver) = control {
        assert_eq!(interrupted, 100);
        driver.done()?;
    }
    if !replay {
        for (o, b) in &loaded {
            verify(&view, o, b, true).await?;
        }
        let audit = phase == "initial" && env::var_os("CHECK_H").is_some();
        let mut cursor = 0;
        if audit {
            assert!(
                seat.fallen_since(0, usize::MAX)
                    .await
                    .map_err(error)?
                    .is_empty()
            );
            crate::questions::before(&view, f, std::path::Path::new(&env::var("DATA")?)).await?;
        }
        for id in &f.withdraw {
            #[cfg(feature = "postgres")]
            seat.withdraw(id).await.map_err(error)?;
            #[cfg(not(feature = "postgres"))]
            seat.withdraw(id).map_err(error)?;
            if audit {
                let mut claims = vec![];
                let mut records = vec![];
                for (mark, r) in seat.fallen_since(cursor, usize::MAX).await.map_err(error)? {
                    cursor = mark;
                    if let Some(s) = r.id.strip_prefix("record:") {
                        let n = s.parse::<u64>()?;
                        records.push(n);
                        if let Some(claim) = f.ids.get(&n) {
                            claims.push(*claim);
                        }
                    }
                }
                claims.sort_unstable();
                records.sort_unstable();
                println!(
                    "WITHDRAW {}",
                    serde_json::json!({"source":id,"claims":claims,"records":records})
                );
            }
        }
    }
    let falls = seat.fallen_since(0, usize::MAX).await.map_err(error)?;
    for (i, (n, _)) in falls.iter().enumerate() {
        assert_eq!(*n, u64::try_from(i)? + 1);
    }
    let fallen: Vec<_> = falls.iter().map(|(_, s)| Ref::from(s)).collect();
    for id in &f.withdraw {
        assert_eq!(fallen.iter().filter(|r| r.id == *id).count(), 1);
    }
    // Receipts are audit evidence only. Even the final cursor comes from read.
    for (o, last) in owners.iter().zip(cursors) {
        let delta = Batch {
            fallen: fallen.clone(),
            upto: Mark {
                record: last,
                withdrawal: u64::try_from(fallen.len())?,
            },
            ..Batch::default()
        };
        view.apply(o, &delta).await.map_err(error)?;
        assert_eq!(view.mark(o).await.map_err(error)?, delta.upto);
    }
    println!(
        "FOLLOW batches={} withdrawals={} falls={}",
        loaded.len(),
        f.withdraw.len(),
        fallen.len()
    );
    Ok(view)
}
