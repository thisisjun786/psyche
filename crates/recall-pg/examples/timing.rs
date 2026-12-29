// SPDX-License-Identifier: AGPL-3.0-only
//! Run `timing load 0 200000`, then ANALYZE.
//! Capture the exact baseline with `timing measure > exact.json`.
//! Compare all-inclusive historical meaning with `timing known-by exact.json`.
//! Compare repeated runs with `timing measure exact.json`.
//! Runs inherit server settings. Keep the corpus fixed until reads finish.
//! On a disposable load, run `timing withdraw 1`, `10`, `100` last, one writer.
//! Alternatively run `timing deep` after a full load to withdraw branching chains.

#[path = "timing/data.rs"]
mod data;
#[path = "timing/inspection.rs"]
mod inspection;

use std::env;
use std::time::{Duration, Instant};

use deadpool_postgres::{Manager, Pool};
use psyche_cognition::mind::ports::{Hit, Item, Scope, View};
use psyche_outlets::{BoxFuture, commit::Unsure};
use psyche_recall_pg::PgView;
use serde_json::{Value, json};
use tokio_postgres::{Config, NoTls};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const K: usize = 10;
const QUERIES: u32 = 100;
const ROUNDS: u32 = 1;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [cmd] if cmd=="load-relations" || cmd=="load-mixed" => inspection::load(&connect().await?,cmd=="load-mixed").await,
        [cmd] if cmd=="inspect" => inspection::measure(&connect().await?).await,
        [cmd, start, count] if cmd == "load" => {
            let start = start.parse()?;
            let count = count.parse()?;
            data::load(&connect().await?, start, count).await
        }
        [cmd, rest @ ..]
            if (cmd == "measure" && rest.len() <= 1)
                || (cmd == "known-by" && rest.len() == 1) =>
        {
            let exact = rest
                .first()
                .map(|path| -> Result<Value> {
                    Ok(serde_json::from_reader(std::fs::File::open(path)?)?)
                })
                .transpose()?;
            measure(&connect().await?, exact.as_ref(), cmd == "known-by").await
        }
        [cmd, size] if cmd == "withdraw" && matches!(size.as_str(), "1" | "10" | "100") => {
            data::withdraw(&connect().await?, size.parse()?,false).await
        }
        [cmd] if cmd=="after-recovery" => data::withdraw(&connect().await?,1,true).await,
        [cmd] if cmd=="deep" => data::deep(&connect().await?).await,
        _ => Err("usage: timing load START COUNT | load-relations | load-mixed | inspect | measure [EXACT.json] | known-by EXACT.json | after-recovery | deep | withdraw 1|10|100".into()),
    }
}

async fn connect() -> Result<PgView> {
    let mut config: Config = env::var("DATABASE_URL")?.parse()?;
    config.connect_timeout(Duration::from_secs(10));
    let pool = Pool::builder(Manager::new(config, NoTls))
        .max_size(4)
        .build()?;
    Ok(PgView::new(pool, i32::try_from(data::DIMS)?)
        .await
        .map_err(|e| e.0)?)
}

#[derive(Default)]
struct Samples {
    times: Vec<Duration>,
    hits: usize,
}

impl Samples {
    async fn time(
        &mut self,
        call: BoxFuture<'_, std::result::Result<Vec<Hit>, Unsure>>,
    ) -> Result<Vec<Hit>> {
        let start = Instant::now();
        let hits = call.await.map_err(|e| e.0)?;
        self.times.push(start.elapsed());
        self.hits += hits.len();
        Ok(hits)
    }

    fn summary(self) -> Value {
        let mut stats = latency(self.times);
        stats["hits"] = json!(self.hits);
        stats
    }
}

fn latency(mut times: Vec<Duration>) -> Value {
    times.sort_unstable();
    let n = times.len();
    let ms = |p: usize| times[(n * p).div_ceil(100) - 1].as_secs_f64() * 1000.0;
    json!({"n": n, "p50_ms": ms(50), "p95_ms": ms(95)})
}

fn identity(hit: &Hit) -> String {
    match &hit.item {
        Item::Claim(seq) => format!("claim:{seq}"),
        Item::Said(line) => format!("line:{}:{}", line.id, line.revision),
    }
}

fn identities(hits: &[Hit]) -> Vec<String> {
    hits.iter().map(identity).collect()
}

async fn measure(view: &impl View, exact: Option<&Value>, historical: bool) -> Result<()> {
    let owner = data::owner(0)?;
    let mark = view.mark(&owner).await.map_err(|e| e.0)?;
    let size = u32::try_from(mark.record)?;
    if size < QUERIES || mark.withdrawal != 0 {
        return Err("load at least 100 records for o0 without withdrawals".into());
    }
    let workload = json!({
        "version": 1, "owner": owner.person(), "records": size,
        "dims": data::DIMS, "queries": QUERIES, "rounds": ROUNDS, "k": K
    });
    if let Some(base) = exact
        && (base["workload"] != workload || base["mode"] != "exact")
    {
        return Err("expected an exact report for this workload".into());
    }

    let mut scope = Scope::default();
    if historical {
        let end = data::Record::new(0, size)?.span().to.ok_or("missing end")?;
        scope.known_by = Some(end);
    }
    let mut overall = Samples::default();
    let mut meaning = Samples::default();
    let mut words = Samples::default();
    let mut links = Samples::default();
    let mut time = Samples::default();
    let mut answers = Vec::new();
    let mut matches = 0_u32;
    for round in 0..ROUNDS {
        for q in 0..QUERIES {
            // Stratify across the entire journal and reuse the same inputs each round.
            let seq = 1 + u32::try_from(u64::from(q) * u64::from(size) / u64::from(QUERIES))?;
            let record = data::Record::new(0, seq)?;
            let vector = record.query();
            let mut answer = json!({"round": round, "seq": seq});
            let hits = if historical {
                meaning
                    .time(view.by_meaning(&owner, &vector, scope, K))
                    .await?
            } else {
                let query = record.words();
                let seeds = [Item::Claim(u64::from(seq))];
                let span = record.span();
                let start = Instant::now();
                let (m, w, l, t) = tokio::join!(
                    meaning.time(view.by_meaning(&owner, &vector, scope, K)),
                    words.time(view.by_words(&owner, &query, scope, K)),
                    links.time(view.by_links(&owner, &seeds, &[], scope, K)),
                    time.time(view.by_time(&owner, span, scope, K)),
                );
                overall.times.push(start.elapsed());
                let (m, w, l, t) = (m?, w?, l?, t?);
                overall.hits += m.len() + w.len() + l.len() + t.len();
                answer["by_words"] = json!(identities(&w));
                answer["by_links"] = json!(identities(&l));
                answer["by_time"] = json!(identities(&t));
                m
            };
            let ids = identities(&hits);
            answer["top10"] = json!(ids);
            if let Some(base) = exact {
                let reference = &base["answers"][answers.len()];
                if reference["seq"] != seq || reference["round"] != round {
                    return Err("missing or mismatched baseline query".into());
                }
                let expected: [String; K] = serde_json::from_value(reference["top10"].clone())?;
                let common = expected.iter().filter(|id| ids.contains(id)).count();
                matches += u32::try_from(common)?;
                answer["matches"] = json!(common);
                answer["same_order"] = json!(ids == expected);
            } else if ids.len() != K || ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id))
            {
                return Err(format!("expected ten distinct exact hits for seq {seq}").into());
            }
            answers.push(answer);
        }
    }
    let mut report = json!({
        "mode": match (historical, exact) {
            (true, _) => "known_by",
            (false, Some(_)) => "comparison",
            (false, None) => "exact",
        },
        "workload": workload,
        "by_meaning": meaning.summary(),
        "answers": answers,
    });
    if let Some(end) = scope.known_by {
        report["known_by"] = json!(end.0);
    } else {
        report["overall"] = overall.summary();
        report["by_words"] = words.summary();
        report["by_links"] = links.summary();
        report["by_time"] = time.summary();
    }
    if exact.is_some() {
        let total = QUERIES * ROUNDS * u32::try_from(K)?;
        report["recall@10"] = json!(f64::from(matches) / f64::from(total));
        report["worst_hits_at_10"] = json!(
            report["answers"]
                .as_array()
                .ok_or("missing answers")?
                .iter()
                .filter_map(|a| a["matches"].as_u64())
                .min()
        );
    }
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
