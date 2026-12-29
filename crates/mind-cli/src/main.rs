// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
mod client;
mod drive;
mod embedding;
mod index;
mod ingest;
mod ledger;
mod report;
mod search;
mod seat;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result};
use chrono::{DateTime, FixedOffset};
use clap::{Args, Parser};
use client::Client;
use ledger::Ledger;
use serde_json::{Value, json};
use std::time::Instant;
use std::{env, path::PathBuf, process::ExitCode, sync::Arc};
use tokio::sync::Semaphore;

#[derive(Parser)]
#[command(
    name = "psyche-mind",
    about = "Store and search conversations in single-owner spaces",
    after_help = "Ingest and answer send text to the model endpoint set by ICARUS_BASE_URL. \
                  Supply ICARUS_API_KEY through the environment. Name the models with \
                  PSYCHE_MEMORY_MODEL and PSYCHE_ANSWER_MODEL. Search uses local models. \
                  Set PSYCHE_HOME to choose the storage directory."
)]
enum Command {
    /// Download and verify the local encoder and optional reranker.
    Fetch,
    /// Read JSON lines from stdin and send text to the configured model for extraction.
    #[command(
        after_help = "Each line needs session, id, speaker, at (RFC 3339) and text. \
        Set person=true only on confirmed owner lines with the same speaker label. \
        Set space on each line or pass --space. An empty input resumes pending work. \
        Set ICARUS_BASE_URL and ICARUS_API_KEY in the environment."
    )]
    Ingest(ingest::Ingest),
    /// Print the memory text, its sources and the ranked matches as JSON.
    Search(Query),
    /// Run search and send the question and memory text to the configured model.
    #[command(after_help = "Set ICARUS_BASE_URL and ICARUS_API_KEY in the environment.")]
    Answer(Query),
    /// Withdraw one source and dependent records.
    Forget {
        #[command(flatten)]
        space: Space,
        /// Original input ID to withdraw. The ID cannot be reused.
        #[arg(long)]
        id: String,
    },
    /// Count spaces or show the records and pending work in one space.
    Stats {
        #[arg(long)]
        space: Option<String>,
    },
}

#[derive(Args)]
struct Space {
    /// Name of a space belonging to one owner.
    #[arg(long)]
    space: String,
}

#[derive(Args)]
struct Query {
    #[command(flatten)]
    space: Space,
    /// Text to recall memories for.
    #[arg(long)]
    question: String,
    /// Reference time in RFC 3339 format (default: current time).
    #[arg(long, value_parser = DateTime::parse_from_rfc3339)]
    now: Option<DateTime<FixedOffset>>,
    /// Maximum tokens for the complete memory text, from 1 to 32768.
    #[arg(long, default_value_t = 8192,value_parser=clap::value_parser!(u32).range(1..=32768))]
    tokens: u32,
    /// Deadline per recall pass, including reranking (default: live turn, 1500 ms).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    recall_ms: Option<u64>,
}

fn home() -> Result<PathBuf> {
    Ok(match env::var_os("PSYCHE_HOME").filter(|p| !p.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => {
            PathBuf::from(env::var_os("HOME").context("set PSYCHE_HOME or HOME")?).join(".psyche")
        }
    }
    .join("mind"))
}

async fn execute(command: Command) -> Result<Option<Value>> {
    if matches!(command, Command::Ingest(_) | Command::Answer(_)) {
        client::slot_limit()?;
    }
    let home = home()?;
    let answering = matches!(command, Command::Answer(_));
    let value = match command {
        Command::Stats { space: Some(space) } => Ledger::open(&home, &space)?.stats(),
        Command::Stats { space: None } => {
            let mut count = 0;
            if home.try_exists()? {
                for dir in home.read_dir()? {
                    if dir?.path().join("ledger.sqlite").is_file() {
                        count += 1;
                    }
                }
            }
            Ok(json!({"spaces":count}))
        }
        Command::Forget { space, id } => {
            let mut ledger = Ledger::open(&home, &space.space)?;
            let withdrawn = ledger.forget(&id)?;
            index::sync(&mut ledger).await?;
            Ok(json!({"withdrawn":withdrawn,"stats":ledger.stats()?}))
        }
        Command::Ingest(request) => {
            anyhow::ensure!(request.run(&home).await?, "one or more spaces failed");
            return Ok(None);
        }
        Command::Search(q) | Command::Answer(q) => {
            let space = &q.space.space;
            let ledger = Ledger::open(&home, space)?;
            // Keep the space lease through the answer's final send.
            // A comparison is optional: without a memory model there is none.
            let memory = if answering {
                Client::memory(space, Arc::new(Semaphore::new(1))).ok()
            } else {
                None
            };
            let models = index::Models::settings(&home);
            let (mut out, seat) = search::search(ledger, &q, models, memory.as_ref()).await?;
            if answering {
                anyhow::ensure!(out["embed_failed"] == 0, "question embedding failed");
                let client = Client::answering(space)?;
                let start = Instant::now();
                let answer = client
                    .answer(
                        &seat.owner,
                        out["text"].as_str().context("missing memories")?,
                        &q.question,
                        out["now"].as_str().context("missing time")?,
                    )
                    .await;
                let report = client.report();
                if answer.is_err() {
                    eprintln!("{report}");
                }
                out["answer"] = json!(answer?);
                out["answer_ms"] = json!(start.elapsed().as_millis());
                out["tokens"] = report["tokens"].clone();
                out["calls"] = report;
            }
            Ok(out)
        }
        Command::Fetch => index::Models::settings(&home).fetch(),
    }?;
    Ok(Some(value))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let start = Instant::now();
    match execute(Command::parse()).await {
        Ok(Some(mut value)) => {
            value["total_ms"] = json!(start.elapsed().as_millis());
            println!("{value}");
            ExitCode::SUCCESS
        }
        Ok(None) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", json!({"error":error.to_string()}));
            ExitCode::FAILURE
        }
    }
}
