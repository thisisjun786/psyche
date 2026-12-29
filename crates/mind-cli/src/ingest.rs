// SPDX-License-Identifier: AGPL-3.0-only
use crate::{Client, Ledger};
use anyhow::{Context, Result, ensure};
use clap::Args;
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::BufRead, path::Path, sync::Arc, time::Instant};
use tokio::sync::Semaphore;

#[derive(Args)]
pub struct Ingest {
    /// Default for rows without their own space.
    #[arg(long)]
    space: Option<String>,
    /// Maximum simultaneous model requests across all spaces, from 1 to 256.
    #[arg(long,default_value_t=8,value_parser=clap::value_parser!(u32).range(1..=256))]
    jobs: u32,
    /// Stop after extraction, before deriving further memories.
    #[arg(long)]
    no_think: bool,
    /// Also ask the model how new statements relate to earlier ones. By
    /// default code links repeats and `answer` compares one pair if needed.
    #[arg(long, conflicts_with = "no_think")]
    compare: bool,
}

impl Ingest {
    pub async fn run(self, home: &Path) -> Result<bool> {
        let mut groups = BTreeMap::<String, Vec<u8>>::new();
        for (i, line) in std::io::stdin().lock().lines().enumerate() {
            let line = line?;
            let value: Value =
                serde_json::from_str(&line).with_context(|| format!("invalid line {}", i + 1))?;
            let space = match value.get("space") {
                Some(s) => s.as_str(),
                None => self.space.as_deref(),
            }
            .context("set --space or provide space in every row")?;
            ensure!(
                value.get("speaker").is_some(),
                "missing speaker at line {}",
                i + 1
            );
            let bytes = groups.entry(space.into()).or_default();
            bytes.extend_from_slice(line.as_bytes());
            bytes.push(b'\n');
        }
        if groups.is_empty() {
            groups.insert(
                self.space.clone().context("empty input requires --space")?,
                vec![],
            );
        }
        let jobs = usize::try_from(self.jobs)?;
        let permits = Arc::new(Semaphore::new(jobs));
        let mut spaces = stream::iter(groups)
            .map(|(space, bytes)| {
                let permits = permits.clone();
                async move {
                    let start = Instant::now();
                    let work = Work {
                        space: &space,
                        permits,
                        width: jobs,
                        depth: match (self.no_think, self.compare) {
                            (true, _) => Depth::Extract,
                            (false, false) => Depth::Think,
                            (false, true) => Depth::Compare,
                        },
                    };
                    let outcome = work.process(home, &bytes).await;
                    let mut out = outcome.unwrap_or_else(|e| json!({"error":e.to_string()}));
                    let ok = out.get("error").is_none()
                        && out["pending"]["extraction"] == json!([])
                        && out["pending"]["thought"] == json!([]);
                    out["space"] = json!(space);
                    out["total_ms"] = json!(start.elapsed().as_millis());
                    println!("{out}");
                    ok
                }
            })
            .buffer_unordered(128);
        let mut ok = true;
        while let Some(success) = spaces.next().await {
            ok &= success;
        }
        Ok(ok)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    Extract,
    Think,
    Compare,
}

struct Work<'a> {
    space: &'a str,
    permits: Arc<Semaphore>,
    width: usize,
    depth: Depth,
}

impl Work<'_> {
    async fn process(self, home: &Path, bytes: &[u8]) -> Result<Value> {
        let dir = home.to_owned();
        let name = self.space.to_owned();
        let mut ledger = tokio::task::spawn_blocking(move || Ledger::open(&dir, &name)).await??;
        let inserted = ledger.stage(bytes)?;
        let client = Client::memory(self.space, self.permits)?;
        let seat = Arc::new(crate::seat::Seat::new(ledger)?);
        let mut result = crate::drive::run(&seat, &client, self.space, self.depth, self.width)
            .await
            .unwrap_or_else(|e| json!({"error":e.to_string()}));
        result["calls"] = client.report();
        result["inserted"] = json!(inserted);
        result["stats"] = seat
            .lock()
            .map_err(|_| anyhow::anyhow!("ledger unavailable"))?
            .stats()?;
        // With no encoder follow does not keep retry lists between selections.
        if result["vectors"] == false {
            let stats = &result["stats"];
            let lines = stats["sources"].as_u64().context("missing source count")?;
            let claims = stats["claims"].as_u64().context("missing claim count")?;
            result["missing_vectors"] = json!(lines + claims);
        }
        result["tokens"] = result["calls"]["tokens"].clone();
        Ok(result)
    }
}
