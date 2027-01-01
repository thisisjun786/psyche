// SPDX-License-Identifier: AGPL-3.0-only
//! Lachesis against Icarus alone and one mood against another. It answers from
//! a script unless `--live` is given.
mod fair;

use fair::{CALLS_PER_ARM, EFFORT, MAX_OUTPUT, MODEL, compare, meter::Meter, mood, scripted};
use psys_model::{Clock, Connection, Gateway};
use psys_outlets::{model::Model, thinking::Protocol};
use psys_types::At;
use serde_json::{Value, json};
use std::{
    process::ExitCode,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

const BASE: &str = "https://api.experientiallabs.ai/v1";
/// Live sends of one run, unless `--calls` lowers or raises it.
const LIVE_CALLS: usize = 24;
const USAGE: &str = "Usage: lachesis [--live] [--calls N] [--trials N] [--only id,id]";

struct Wall;
impl Clock for Wall {
    fn now(&self) -> At {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        At(since.unwrap_or_default().as_millis() as u64)
    }
}

/// `EXPERIENTIAL_API_KEY`, else the provider in the OMP settings. RIYA follows
/// a key reference itself.
fn key() -> Option<String> {
    if let Ok(key) = std::env::var("EXPERIENTIAL_API_KEY") {
        return Some(key);
    }
    let path = std::env::home_dir()?.join(".omp/agent/models.yml");
    let settings = std::fs::read_to_string(path).ok()?;
    let settings: serde_norway::Value = serde_norway::from_str(&settings).ok()?;
    let provider = &settings["providers"]["experiential"];
    let same = provider["baseUrl"].as_str()?.trim_end_matches('/') == BASE;
    same.then(|| provider["apiKey"].as_str().map(str::to_owned))?
}

/// What the provider reported for each send.
type Bills = Arc<Mutex<Vec<Value>>>;

fn live(key: String, bills: Bills) -> Option<Arc<dyn Model>> {
    let connection = Connection {
        protocol: Protocol::Chat,
        url: BASE.into(),
        key,
        account: "evaluation".into(),
    };
    let wall = Arc::new(Wall);
    let gateway = Gateway::open_connection(&connection, "evaluation".into(), wall, |_| {}).ok()?;
    Some(Arc::new(gateway.with_riya_receipts(move |bill| {
        let usage = bill.measurement.usage;
        bills.lock().unwrap().push(json!({
            "model": usage.model,
            "input": bill.prompt_tokens,
            "output": usage.output,
            "cost_usd": bill.cost_usd,
        }));
    })))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let (mut online, mut calls, mut trials) = (false, LIVE_CALLS, 1);
    let mut only: Vec<String> = vec![];
    while let Some(arg) = args.next() {
        let number = |next: Option<String>| next.and_then(|n| n.parse().ok());
        let known = match arg.as_str() {
            "--live" => {
                online = true;
                true
            }
            "--calls" => number(args.next()).map(|n| calls = n).is_some(),
            "--trials" => number(args.next()).map(|n| trials = n).is_some(),
            "--only" => {
                let ids = args.next().unwrap_or_default();
                only = ids.split(',').map(str::to_owned).collect();
                true
            }
            _ => false,
        };
        if !known {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    }
    let bills = Bills::default();
    let (model, cap) = if online {
        let Some(model) = key().and_then(|key| live(key, bills.clone())) else {
            eprintln!("No usable Experiential key.");
            return ExitCode::from(2);
        };
        (model, calls)
    } else {
        let model: Arc<dyn Model> = scripted::Scripted::new(scripted::eager);
        (model, usize::MAX)
    };
    let meter = Meter::new(model, cap);
    let named = |id: &str| only.is_empty() || only.iter().any(|name| name == id);
    // Without names, a live run stays with the pilot.
    let chosen =
        |case: &fair::cases::Case| named(case.id) && (!only.is_empty() || !online || case.pilot);
    let moods = mood::run(&meter, trials, &named).await;
    let roles = compare(&meter, trials, &chosen).await;
    let bills = bills.lock().unwrap();
    let served = |bill: &Value| bill["model"].as_str().is_none_or(|model| model == MODEL);
    let same_model = bills.iter().all(served);
    let passed = moods.holds && roles.holds && same_model;
    let report = json!({
        "protocol": {
            "provider": if online { "experiential" } else { "scripted" },
            "model": MODEL, "effort": EFFORT, "max_output": MAX_OUTPUT,
            "calls_per_arm": CALLS_PER_ARM, "calls_allowed": online.then_some(calls),
            "calls_used": meter.used(), "trials": trials, "same_model": same_model,
        },
        "bills": *bills,
        "mood_pairs": moods,
        "lachesis_against_icarus_alone": roles,
        "passed": passed,
    });
    println!("{report:#}");
    if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
