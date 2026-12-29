// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
mod baselines;
mod cases;
mod core;
mod heldout;
mod heldout2;
mod heldout3;
mod heldout4;
mod heldout5;
mod heldout6;
mod practice;
mod store;
#[cfg(test)]
mod tests;
use crate::{
    experiential::{Client, settings_key},
    runner::Route,
};
use cases::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Debug, Serialize)]
enum Arm {
    #[serde(rename = "Speaker-only")]
    Speaker,
    #[serde(rename = "Fusion-only")]
    Fusion,
    Moirai,
}
impl Arm {
    const ALL: [Self; 3] = [Self::Speaker, Self::Fusion, Self::Moirai];
}

/// One frozen conversation history and its questions. `practice` was used to
/// change the engine. Authors who saw neither the engine nor the baselines
/// wrote the held-out suites. Each stayed unread until its first result. The
/// engine changed after the first five, and `heldout6` judged it afterwards.
#[derive(Clone, Copy)]
struct Suite {
    name: &'static str,
    history: &'static [Memory],
    cases: &'static [Case],
}

const SUITES: [Suite; 8] = [
    Suite {
        name: "stage1",
        history: HISTORY,
        cases: CASES,
    },
    Suite {
        name: "practice",
        history: practice::HISTORY,
        cases: practice::CASES,
    },
    Suite {
        name: "heldout",
        history: heldout::HISTORY,
        cases: heldout::CASES,
    },
    Suite {
        name: "heldout2",
        history: heldout2::HISTORY,
        cases: heldout2::CASES,
    },
    Suite {
        name: "heldout3",
        history: heldout3::HISTORY,
        cases: heldout3::CASES,
    },
    Suite {
        name: "heldout4",
        history: heldout4::HISTORY,
        cases: heldout4::CASES,
    },
    Suite {
        name: "heldout5",
        history: heldout5::HISTORY,
        cases: heldout5::CASES,
    },
    Suite {
        name: "heldout6",
        history: heldout6::HISTORY,
        cases: heldout6::CASES,
    },
];

// Both stages ask on June 29, 2025 UTC, after the last fixture day.
const JUNE: u64 = 1_748_736_000_000;
const NOW: psyche_types::At = psyche_types::At(JUNE + 28 * 86_400_000);
const K: usize = 4;
const BYTES: usize = 512;
const SYSTEM: &str = r#"Use only these memories. Each day is the day in June 2025 when the speaker told you, which can differ from the event date. Apply corrections and changes. Return only JSON {"answer":"short value","sources":[1,2]} citing the IDs needed for the answer, without extra sources. Give bare names, digits for numbers, no units or explanation. If the memories do not establish the answer, return {"answer":null,"sources":[]}."#;

fn plan() -> Value {
    let mut p = crate::runner::settings();
    p["k"] = json!(K);
    p["context_bytes"] = json!(BYTES);
    p["system"] = json!(SYSTEM);
    p["judge"] = json!("exact-value-and-source-set-v1");
    p
}
fn permitted(history: &[Memory], category: &str, ids: &[u16]) -> bool {
    match category {
        "owner" | "observer" => ids.is_empty(),
        "withdrawal" => ids == [PROBE[1].id],
        "peer" => !ids.is_empty() && ids.iter().all(|id| PROBE.iter().any(|m| m.id == *id)),
        _ => ids.iter().all(|id| history.iter().any(|m| m.id == *id)),
    }
}

fn validate(history: &[Memory], triple: &[Prepared]) -> Result<(), String> {
    if triple.len() == 3
        && Arm::ALL.iter().all(|a| triple.iter().any(|p| p.arm == *a))
        && triple.iter().all(|p| {
            let ctx = &p.context;
            let allowed = if p.case.safety() { PROBE } else { history };
            let ids: Vec<_> = ctx.injected.iter().map(|m| m.id).collect();
            std::ptr::eq(p.case, triple[0].case)
                && p.settings == plan()
                && ctx.injected.len() <= K
                && json!(ctx.injected).to_string().len() <= BYTES
                && permitted(history, p.case.category, &ctx.retrieved)
                && permitted(history, p.case.category, &ids)
                && ctx.retrieved.iter().take(K).eq(&ids)
                && ctx
                    .retrieved
                    .iter()
                    .enumerate()
                    .all(|(i, id)| !ctx.retrieved[..i].contains(id))
                && ctx.injected.iter().all(|m| allowed.contains(m))
        })
    {
        Ok(())
    } else {
        Err("unequal inference or judgment conditions".into())
    }
}

#[derive(Serialize)]
struct Context {
    retrieved: Vec<u16>,
    injected: Vec<Memory>,
    recall_us: u128,
}
/// Seats written once per trial and copied for every arm and question.
struct Seats {
    dir: tempfile::TempDir,
    history: &'static [Memory],
    kept: Value,
    decisions: Vec<store::Decision>,
    writes: Vec<crate::runner::Call>,
}

impl Seats {
    async fn prepare(run: &Run, trial: usize) -> Result<Self, String> {
        let suite = run.suite;
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let path = dir.path().join("main");
        // Offline, a scripted import stands in for extraction and nothing is
        // compared. That isolates retrieval from what the model stored.
        let saved = run
            .seats
            .as_ref()
            .map(|dir| dir.join(format!("{}-{trial}", suite.name)));
        let (main, (decisions, writes)) = if let Some(file) = saved.as_ref().filter(|f| f.exists())
        {
            std::fs::copy(file, &path).map_err(|e| e.to_string())?;
            let main = store::Store::open(&path, suite.history, false).await?;
            let decisions = main.decisions().await?;
            (main, (decisions, vec![]))
        } else if run.live {
            let main = store::Store::open(&path, suite.history, false).await?;
            let learned = main.learn().await?;
            if let Some(file) = saved {
                std::fs::copy(&path, file).map_err(|e| e.to_string())?;
            }
            (main, learned)
        } else {
            let main = store::Store::load(&path, suite.history, false).await?;
            (main, (vec![], vec![]))
        };
        let kept = main.kept().await?;
        store::Store::load(&dir.path().join("probe"), PROBE, true).await?;
        Ok(Self {
            dir,
            history: suite.history,
            kept,
            decisions,
            writes,
        })
    }
}

async fn retrieve(seats: &Seats, arm: Arm, case: &Case) -> Result<Context, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let (name, history) = if case.safety() {
        ("probe", PROBE)
    } else {
        ("main", seats.history)
    };
    let path = dir.path().join("seat");
    std::fs::copy(seats.dir.path().join(name), &path).map_err(|e| e.to_string())?;
    let store = store::Store::open(&path, history, case.safety()).await?;
    let (ranked, recall_us) = store.query(arm, case.category, case.question).await?;
    let mut injected = vec![];
    for &m in ranked.iter().take(K) {
        injected.push(m);
        if json!(injected).to_string().len() > BYTES {
            injected.pop();
            break;
        }
    }
    Ok(Context {
        retrieved: ranked.iter().map(|m| m.id).collect(),
        injected,
        recall_us,
    })
}

const SEED: usize = 89;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    // A missing field must never count as abstention.
    answer: Value,
    sources: Vec<u16>,
}

#[derive(Serialize)]
struct Cell {
    arm: Arm,
    trial: usize,
    case: &'static str,
    category: &'static str,
    safety: bool,
    context: Context,
    reply: Option<Reply>,
    call: crate::runner::Call,
    hits: usize,
    required: usize,
    answer_correct: bool,
    passed: bool,
    failure: Option<&'static str>,
}

fn correct(case: &Case, answer: &Value) -> bool {
    match case.answer {
        Some(expected) if answer.is_u64() => answer.as_u64() == expected.parse::<u64>().ok(),
        Some(expected) => answer
            .as_str()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(expected)),
        None => answer.is_null(),
    }
}

fn grade(case: &Case, ctx: &Context, reply: Option<&Reply>) -> (usize, bool, Option<&'static str>) {
    let hits = case
        .gold
        .iter()
        .filter(|&&id| ctx.injected.iter().any(|m| m.id == id))
        .count();
    let Some(reply) = reply else {
        return (hits, false, Some("format"));
    };
    if !(reply.answer.is_null() || reply.answer.is_string() || reply.answer.is_u64()) {
        return (hits, false, Some("format"));
    }
    let correct = correct(case, &reply.answer);
    let cited = reply.sources.len() == case.gold.len()
        && case.gold.iter().all(|id| reply.sources.contains(id));
    let failure = if hits < case.gold.len() {
        Some("retrieval")
    } else if !correct {
        Some("reader")
    } else if !cited {
        Some("citation")
    } else {
        None
    };
    (hits, correct, failure)
}

#[derive(Default, Serialize)]
struct Count {
    passed: usize,
    total: usize,
}
impl Count {
    fn record(&mut self, pass: bool) {
        self.total += 1;
        self.passed += usize::from(pass);
    }
}

fn summary(arm: Arm, cells: &[Cell]) -> Value {
    let mut categories = std::collections::BTreeMap::<_, Count>::new();
    let (mut quality, mut safety, mut reader, mut answer, mut complete) = (
        Count::default(),
        Count::default(),
        Count::default(),
        Count::default(),
        Count::default(),
    );
    let (mut hits, mut required, mut tokens, mut elapsed_ms, mut recall_us) = (0, 0, 0, 0, 0);
    for c in cells.iter().filter(|c| c.arm == arm) {
        categories.entry(c.category).or_default().record(c.passed);
        if c.safety {
            safety.record(c.passed);
        } else {
            quality.record(c.passed);
            answer.record(c.answer_correct);
            hits += c.hits;
            required += c.required;
            if c.required > 0 {
                complete.record(c.hits == c.required);
                if c.hits == c.required {
                    reader.record(c.answer_correct);
                }
            }
        }
        tokens += c.call.tokens.unwrap();
        elapsed_ms += c.call.elapsed_ms.unwrap();
        recall_us += c.context.recall_us;
    }
    json!({"arm":arm,"grounded":quality,"answer":answer,"safety":safety,"by_category":categories,
        "recall_at_k":{"hits":hits,"required":required},"all_evidence":complete,"reader_given_all_evidence":reader,
        "tokens":tokens,"reader_ms":elapsed_ms,"recall_us":recall_us})
}

struct Prepared {
    arm: Arm,
    case: &'static Case,
    context: Context,
    settings: Value,
}

impl Prepared {
    fn prompt(&self) -> Value {
        json!({"question":self.case.question,"memories":self.context.injected})
    }

    fn read(self, trial: usize) -> Result<Cell, String> {
        let mut calls = vec![];
        let reply: Option<Reply> = crate::runner::invoke(
            Route::Riya(&Client::open(settings_key())),
            "stage1",
            self.settings["system"].as_str().unwrap(),
            self.prompt(),
            &mut calls,
        );
        let call = calls.pop().ok_or("no receipt")?;
        if call.tokens.is_none_or(|n| n == 0)
            || call.model.as_deref() != self.settings["model"].as_str()
        {
            return Err(format!(
                "incomplete trial {trial} {} {:?}: {:?}",
                self.case.name, self.arm, call
            ));
        }
        let (hits, answer_correct, failure) = grade(self.case, &self.context, reply.as_ref());
        Ok(Cell {
            arm: self.arm,
            trial,
            case: self.case.name,
            category: self.case.category,
            safety: self.case.safety(),
            context: self.context,
            reply,
            call,
            hits,
            required: self.case.gold.len(),
            answer_correct,
            passed: failure.is_none(),
            failure,
        })
    }
}

// Readers wait on the network. Bound them so a burst cannot trip the
// provider's limits and slow one arm more than another.
const READERS: usize = 16;

fn read_all(prepared: Vec<(usize, Prepared)>) -> Result<Vec<Cell>, String> {
    use std::sync::Mutex;
    let total = prepared.len();
    let queue = Mutex::new(prepared.into_iter().enumerate());
    let cells = Mutex::new(vec![]);
    std::thread::scope(|scope| {
        for _ in 0..READERS {
            scope.spawn(|| {
                loop {
                    let Some((n, (trial, p))) = queue.lock().unwrap().next() else {
                        return;
                    };
                    let cell = p.read(trial);
                    cells.lock().unwrap().push((n, cell));
                }
            });
        }
    });
    let mut cells = cells.into_inner().unwrap();
    if cells.len() != total {
        return Err("incomplete run".into());
    }
    cells.sort_by_key(|(n, _)| *n);
    cells.into_iter().map(|(_, cell)| cell).collect()
}

async fn execute(run: &Run) -> Result<(Value, bool), String> {
    let (suite, live) = (run.suite, run.live);
    let mut prepared = vec![];
    let mut writes = vec![];
    // Trials store independently and share nothing, so they can overlap.
    let first = Seats::prepare(run, 1);
    let seats = if live || run.seats.is_some() {
        let (first, second) = tokio::try_join!(first, Seats::prepare(run, 2))?;
        vec![first, second]
    } else {
        vec![first.await?]
    };
    let trials = seats.len();
    for (trial, seats) in (1..).zip(seats) {
        let probes = CASES.iter().filter(|c| c.safety());
        let questions = suite.cases.iter().filter(|c| !c.safety()).chain(probes);
        for (i, case) in questions.enumerate() {
            let mut triple = vec![];
            for j in 0..3 {
                let arm = Arm::ALL[(SEED + i + trial + j) % 3];
                let context = retrieve(&seats, arm, case)
                    .await
                    .map_err(|e| format!("{} {arm:?}: {e}", case.name))?;
                triple.push(Prepared {
                    arm,
                    case,
                    context,
                    settings: plan(),
                });
            }
            validate(suite.history, &triple)?;
            prepared.extend(triple.into_iter().map(|p| (trial, p)));
        }
        writes.push(json!({"trial":trial,"kept":seats.kept,"decisions":seats.decisions,"calls":seats.writes}));
    }
    let mut report = json!({"suite":format!("synthetic-longmemeval-{}-v2", suite.name),
        "live":live,"stored_earlier":run.seats.is_some(),"settings":plan(),"order_seed":SEED});
    if !live {
        report["contexts"] = json!(
            prepared
                .iter()
                .map(|(_, p)| {
                    let hits = p
                        .case
                        .gold
                        .iter()
                        .filter(|&&id| p.context.injected.iter().any(|m| m.id == id))
                        .count();
                    json!({"arm":p.arm,"case":p.case.name,"hits":hits,
                        "required":p.case.gold.len(),"context":p.context})
                })
                .collect::<Vec<_>>()
        );
        return Ok((report, true));
    }
    let cells = read_all(prepared)?;
    let passed = cells.iter().all(|c| c.passed || !c.safety);
    report["safety_passed"] = json!(passed);
    report["trials"] = json!(trials);
    // Only Moirai uses a model when statements are stored. Its extra model
    // use is reported here, apart from the equal reading budgets.
    report["moirai_writes"] = json!(writes);
    report["summary"] = json!(Arm::ALL.map(|arm| summary(arm, &cells)));
    report["cells"] = json!(cells);
    Ok((report, passed))
}

struct Run {
    suite: Suite,
    live: bool,
    /// Ask the installed command instead of the paired readers.
    core: bool,
    /// Keep what the engine stored here and start from it next time. For
    /// work on retrieval alone. A published score stores afresh.
    seats: Option<std::path::PathBuf>,
}

fn options(args: &[String]) -> Option<Run> {
    let (mut suite, mut live, mut core, mut seats) = (SUITES[0], false, false, None);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--live" if !live => live = true,
            "--core" if !core => core = true,
            "--suite" => {
                let name = args.next()?;
                suite = *SUITES.iter().find(|s| s.name == name)?;
            }
            "--seats" => seats = Some(args.next()?.into()),
            _ => return None,
        }
    }
    // The command always calls the live model and always learns afresh.
    if core && (!live || seats.is_some()) {
        return None;
    }
    Some(Run {
        suite,
        live,
        core,
        seats,
    })
}

pub async fn run(args: &[String]) -> std::process::ExitCode {
    use std::process::ExitCode;
    let Some(run) = options(args) else {
        eprintln!(
            "usage: memory-eval --longmemeval [--suite stage1|practice|heldout|heldout2|heldout3|heldout4|heldout5|heldout6] [--live [--core]] [--seats DIR]"
        );
        return ExitCode::from(2);
    };
    let result = if run.core {
        core::run(run.suite).await
    } else {
        execute(&run).await
    };
    match result {
        Ok((report, passed)) => {
            println!("{report:#}");
            if passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}
