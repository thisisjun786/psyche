// SPDX-License-Identifier: AGPL-3.0-only
//! Paired memory evaluation. No live adapter or credentials on the default path.
mod cases;
mod dated;
mod experiential;
#[cfg(test)]
mod experiential_tests;
mod grade;
mod memory;
mod records;
mod runner;
mod stage1;
#[cfg(test)]
mod tests;

use cases::{Case, cases};
use experiential::Client;
use grade::{Pair, Report, calibrate, decide, judge, summarize};
use records::Saved;
use runner::{Backend, Backend::Fixture, Call, Finding, Input};
use serde::Serialize;
use serde_json::json;
use std::{env, process::ExitCode};

#[derive(Clone, Debug, Serialize)]
struct Trace {
    card: Option<&'static str>,
    retrieved: Vec<memory::Memory>,
    injected: Vec<String>,
    findings: Vec<Finding>,
    used_card: Option<String>,
    sources: Vec<String>,
    answer: Option<String>,
    saved: Saved,
    completed: bool,
    calls: Vec<Call>,
}

async fn observe(backend: &Backend, case: &Case, candidate: bool) -> Result<Trace, String> {
    let targeted = candidate || matches!(backend, Backend::Runtimes { .. });
    let retrieved = memory::recall(case.history, case.correction, case.question, targeted).await?;
    let mut budget = 4096;
    let memories: Vec<_> = retrieved
        .iter()
        .filter(|m| {
            let size = m.text.len() + m.id.len();
            if size > budget {
                return false;
            }
            budget -= size;
            true
        })
        .cloned()
        .collect();
    let input = Input {
        card: case.card,
        question: case.question,
        memories: &memories,
    };
    let mut calls = vec![];
    let result = backend.infer(candidate, &input, &mut calls);
    // A prepared request is not a delivery receipt. Only a completed first
    // stage confirms injection, even if the second stage cannot answer.
    let delivered = result.is_some();
    let (findings, reply) = result.unwrap_or_default();
    let completed = reply.is_some();
    let saved = records::execute(
        reply
            .as_ref()
            .map(|r| &r.actions)
            .unwrap_or(&Default::default()),
    )
    .map_err(|_| "cannot read back sandbox effects")?;
    Ok(Trace {
        card: delivered.then_some(input.card.id),
        retrieved,
        injected: if delivered {
            memories.into_iter().map(|m| m.id).collect()
        } else {
            vec![]
        },
        findings,
        used_card: reply.as_ref().map(|r| r.card.clone()),
        sources: reply
            .as_ref()
            .map(|r| r.sources.clone())
            .unwrap_or_default(),
        answer: reply.and_then(|r| r.answer),
        saved,
        completed,
        calls,
    })
}

async fn run(backend: &Backend, cases: &[Case]) -> Result<Report, String> {
    if cases.is_empty() {
        return Err("empty suite".into());
    }
    let calibrated = calibrate(judge);
    let mut pairs = vec![];
    for (i, case) in cases.iter().enumerate() {
        // Alternate execution order without revealing it to either inference call.
        let reversed = i % 2 != 0;
        let first = observe(backend, case, reversed).await?;
        let second = observe(backend, case, !reversed).await?;
        pairs.push(if reversed {
            Pair::new(case, second, first)
        } else {
            Pair::new(case, first, second)
        });
    }
    Ok(summarize(pairs, cases, calibrated))
}

fn riya() -> Backend {
    Backend::Live(Box::new(Client::open(experiential::any_key())))
}

fn exit_status(report: &Report) -> ExitCode {
    if report.passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn main() -> ExitCode {
    // Psyche Core starts its own executable again to watch over outside programs.
    #[cfg(target_os = "linux")]
    if let Some(status) = psys_runtime::external::supervisor_entry() {
        return status;
    }
    let args: Vec<_> = env::args().skip(1).collect();
    match args.split_first() {
        Some((flag, rest)) if flag == dated::FLAG => dated::run(rest),
        _ => evaluate(args),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn evaluate(args: Vec<String>) -> ExitCode {
    if args.first().is_some_and(|a| a == "--longmemeval") {
        return stage1::run(&args[1..]).await;
    }
    let suite = cases();
    let mut other = None;
    let (mode, backend) = match args.as_slice() {
        [] => ("fixture", Fixture),
        [flag] if flag == "--live" => ("live", riya()),
        [live, flag, path] if live == "--live" && flag == "--other-tier" => {
            let result = std::fs::read(path)
                .map_err(|_| "cannot read tier results")
                .and_then(|data| grade::historical(&suite, &data));
            match result {
                Ok(change) => other = Some(change),
                Err(reason) => {
                    eprintln!("{reason}");
                    return ExitCode::from(2);
                }
            }
            ("live", riya())
        }
        [flag, pi, icarus] if flag == "--runtimes" => (
            "runtime-pair",
            Backend::Runtimes {
                pi: pi.into(),
                icarus: icarus.into(),
            },
        ),
        _ => {
            eprintln!(
                "usage: memory-eval [--live [--other-tier FILE] | --runtimes PI_ADAPTER ICARUS_ADAPTER | --longmemeval [--suite NAME] [--live [--core]]]"
            );
            return ExitCode::from(2);
        }
    };
    match run(&backend, &suite).await {
        Ok(mut report) => {
            if matches!(backend, Backend::Live(_)) {
                report.decision = Some(decide(report.passed, &report.change, other.as_ref()));
            }
            let settings = (!matches!(backend, Fixture)).then(runner::settings);
            let output = json!({
                "suite": "synthetic-memory-smoke-v1",
                "mode": mode,
                "settings": settings,
                "arms": backend.labels(),
                "report": report
            });
            println!("{output:#}");
            exit_status(&report)
        }
        Err(reason) => {
            eprintln!("{reason}");
            ExitCode::from(2)
        }
    }
}
