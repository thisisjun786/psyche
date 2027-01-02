// SPDX-License-Identifier: AGPL-3.0-only
//! Run through tests/crash.sh against the dedicated crash database.
use deadpool_postgres::{Manager, Pool};
use psys_cognition::mind::{
    claim::{Claim, Kind, Moment, Quote, Ref, Span},
    ports::{Batch, Mark, Said, View},
};
use psys_outlets::Owner;
use psys_recall_pg::PgView;
use serde_json::json;
use std::{env, error::Error, io::Write, time::Duration};
use tokio_postgres::{Config, NoTls};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn reference(id: String) -> Ref {
    Ref { id, revision: 1 }
}

fn mark(n: u64) -> Mark {
    Mark {
        record: 3 * n,
        withdrawal: 4 * (n / 2),
    }
}

// Each even batch withdraws the preceding acknowledged line and all three records.
fn batch(n: u64) -> Result<Batch> {
    let mut vector = vec![0.0; 384];
    vector[0] = 1.0;
    let line = Said {
        of: None,
        utc_offset_min: None,
        source: reference(format!("line:{n}")),
        session: "crash".into(),
        place: n,
        speaker: "writer".into(),
        person: false,
        other: false,
        at: Moment(i64::try_from(n)?),
        text: format!("Line {n} contains three facts."),
    };
    let mut batch = Batch {
        upto: mark(n),
        ..Batch::default()
    };
    for seq in 3 * n - 2..=3 * n {
        let claim = Claim {
            confidence: None,
            other: false,
            visibility: Default::default(),
            layer: Default::default(),
            revision_state: None,
            kind: Kind::Fact,
            holder: line.speaker.clone(),
            origin: None,
            text: format!("Fact {seq} from line {n}."),
            relation: None,
            about: Vec::new(),
            held: Span::default(),
            said_at: Some(line.at),
            utc_offset_min: line.utc_offset_min,
            held_utc_offset_min: None,
            learned_at: line.at,
            fiction: false,
            evidence: vec![Quote {
                line: line.source.clone(),
                start: 0,
                end: u32::try_from(line.text.len())?,
            }],
            derived_from: Vec::new(),
            replaces: None,
        };
        batch.claims.push((seq, claim, vector.clone()));
    }
    batch.said.push((line, vector));
    if n.is_multiple_of(2) {
        batch.fallen.push(reference(format!("line:{}", n - 1)));
        for seq in 3 * n - 5..=3 * n - 3 {
            batch.fallen.push(reference(format!("record:{seq}")));
        }
    }
    Ok(batch)
}

struct Driver {
    view: PgView,
    pool: Pool,
    owner: Owner,
}

impl Driver {
    async fn apply(&self, n: u64) -> Result<()> {
        self.view
            .apply(&self.owner, &batch(n)?)
            .await
            .map_err(|e| e.0)?;
        println!("ACK {n}");
        std::io::stdout().flush()?;
        Ok(())
    }

    // Check physical multiplicity even for documents hidden by withdrawals.
    async fn verify(&self, end: u64) -> Result<()> {
        let actual = self.view.mark(&self.owner).await.map_err(|e| e.0)?;
        assert_eq!(actual, mark(end), "batch {end}");
        let mut lines = Vec::new();
        let mut claims = Vec::new();
        let mut docs = Vec::new();
        let mut falls = Vec::new();
        for n in 1..=end {
            let input = batch(n)?;
            let fallen = !n.is_multiple_of(2) && n < end;
            for (line, _) in input.said {
                let body = json!({
                    "source": line.source, "session": line.session, "place": line.place,
                    "speaker": line.speaker, "at": line.at, "text": line.text
                });
                let expected = if fallen { json!({}) } else { body };
                docs.push(json!([line.source, null, expected, fallen]));
                if !fallen {
                    lines.push(line);
                }
            }
            for (seq, claim, _) in input.claims {
                let key = reference(format!("record:{seq}"));
                let expected = if fallen { json!({}) } else { json!(claim) };
                docs.push(json!([key, seq, expected, fallen]));
                if !fallen {
                    claims.push((seq, claim));
                }
            }
            falls.extend(input.fallen);
        }
        let db = self.pool.get().await?;
        if end > 0 {
            let row = db
                .query_one("SELECT record, withdrawal FROM psyche_atropos.marks", &[])
                .await?;
            let record: i64 = row.try_get(0)?;
            let withdrawal: i64 = row.try_get(1)?;
            assert_eq!(u64::try_from(record)?, actual.record);
            assert_eq!(u64::try_from(withdrawal)?, actual.withdrawal);
        }
        let rows = db
            .query(
                "SELECT jsonb_build_array(ref, seq, body, fallen)
                 FROM psyche_atropos.docs",
                &[],
            )
            .await?;
        let mut stored: Vec<serde_json::Value> = rows.iter().map(|r| r.get(0)).collect();
        stored.sort_by_cached_key(ToString::to_string);
        docs.sort_by_cached_key(ToString::to_string);
        assert_eq!(stored, docs, "physical documents at batch {end}");
        let residue: i64 = db
            .query_one(
                "SELECT count(*) FROM psyche_atropos.docs d WHERE fallen AND (
                body <> '{}' OR words <> ''::tsvector OR known <> 0 OR starts IS NOT NULL
                OR ends IS NOT NULL OR uttered IS NOT NULL OR cardinality(names) <> 0
                OR subject IS NOT NULL OR object IS NOT NULL OR cardinality(evidence) <> 0
                OR replaces IS NOT NULL OR embedding IS NOT NULL OR dims IS NOT NULL
                OR replaced_at IS NOT NULL OR replaced_by IS NOT NULL OR closed_at IS NOT NULL
                OR cardinality(undecided) <> 0 OR cardinality(repeats) <> 0
                OR EXISTS (SELECT FROM psyche_atropos.dependencies x
                           WHERE x.owner=d.owner AND x.child=d.ref))",
                &[],
            )
            .await?
            .try_get(0)?;
        assert_eq!(residue, 0, "withdrawn payload at batch {end}");
        let mismatches: i64 = db.query_one(
            "WITH live AS (SELECT owner,ref,seq,embedding FROM psyche_atropos.docs WHERE NOT fallen)
             SELECT count(*) FROM live l
             FULL JOIN psyche_atropos.live_vectors v USING(owner,ref)
             FULL JOIN psyche_atropos.live_times t USING(owner,ref)
             WHERE l.ref IS NULL OR v.ref IS NULL OR t.ref IS NULL
                OR l.seq IS DISTINCT FROM v.seq OR l.seq IS DISTINCT FROM t.seq
                OR l.embedding IS DISTINCT FROM v.embedding",
            &[],
        ).await?.try_get(0)?;
        assert_eq!(mismatches, 0, "live projections at batch {end}");
        let mut withdrawn = Vec::new();
        for row in db
            .query("SELECT ref FROM psyche_atropos.falls", &[])
            .await?
        {
            withdrawn.push(serde_json::from_value::<Ref>(row.try_get(0)?)?);
        }
        withdrawn.sort();
        falls.sort();
        assert_eq!(withdrawn, falls, "withdrawals at batch {end}");
        drop(db);

        // Include withdrawn IDs in both requests so a visibility leak fails too.
        let refs: Vec<_> = (1..=end).map(|n| reference(format!("line:{n}"))).collect();
        let seqs: Vec<_> = (1..=3 * end).collect();
        let visible = self
            .view
            .lines(&self.owner, &refs, 0)
            .await
            .map_err(|e| e.0)?;
        assert_eq!(visible, lines, "visible lines at batch {end}");
        let kept = self
            .view
            .claims(&self.owner, &seqs)
            .await
            .map_err(|e| e.0)?;
        let mut visible: Vec<_> = kept.into_iter().map(|k| (k.seq, k.claim)).collect();
        visible.sort_by_key(|(seq, _)| *seq);
        assert_eq!(visible, claims, "visible claims at batch {end}");
        Ok(())
    }

    async fn recover(&self, n: u64) -> Result<()> {
        // The shell witnessed ACK n-1 before killing the writer in batch n.
        // Never repair a partial transaction before checking its contents.
        let actual = self.view.mark(&self.owner).await.map_err(|e| e.0)?;
        let end = if actual == mark(n) { n } else { n - 1 };
        self.verify(end).await?;
        println!("RECOVERED {end} pending={n}");
        if end < n {
            self.apply(n).await?;
            self.verify(n).await?;
        }
        self.apply(n).await?;
        self.verify(n).await
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let mode = args.next().ok_or("missing mode")?;
    let cycle: u64 = args.next().ok_or("missing cycle")?.parse()?;
    if !(1..=100).contains(&cycle) {
        return Err("cycle outside 1..=100".into());
    }
    let mut cfg: Config = env::var("DATABASE_URL")?.parse()?;
    cfg.connect_timeout(Duration::from_secs(5));
    if mode == "write" {
        cfg.application_name(format!("w2-{cycle}"));
    }
    let pool = Pool::builder(Manager::new(cfg, NoTls))
        .max_size(2)
        .build()?;
    let db = pool.get().await?;
    let id: String = db
        .query_one(
            "SELECT system_identifier::text FROM pg_control_system()
             WHERE current_database() = 'postgres' AND current_user = 'postgres'",
            &[],
        )
        .await?
        .try_get(0)?;
    if id != env::var("CRASH_CLUSTER")? {
        return Err("tunnel points to a different cluster".into());
    }
    drop(db);
    let driver = Driver {
        view: PgView::new(pool.clone(), 384).await.map_err(|e| e.0)?,
        pool,
        owner: Owner::new("w2", "crash", "writer").ok_or("invalid owner")?,
    };
    let n = 2 * cycle;
    match mode.as_str() {
        "init" if cycle == 1 => {
            driver.view.clear(&driver.owner).await.map_err(|e| e.0)?;
            driver.verify(0).await
        }
        "check" => driver.verify(n - 2).await,
        "write" => {
            driver.apply(n - 1).await?;
            driver.apply(n).await?;
            Err("writer survived pending apply".into())
        }
        "recover" => driver.recover(n).await,
        _ => Err("invalid mode or cycle".into()),
    }
}
