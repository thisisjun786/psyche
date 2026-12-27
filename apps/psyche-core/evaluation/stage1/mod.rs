// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
mod baselines;
mod cases;
mod store;
#[cfg(test)]
mod tests;
use cases::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Debug, Serialize)]
enum Arm {
    #[serde(rename = "Honcho-only")]
    Honcho,
    #[serde(rename = "Hindsight-only")]
    Hindsight,
    Moirai,
}
impl Arm {
    const ALL: [Self; 3] = [Self::Honcho, Self::Hindsight, Self::Moirai];
}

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
fn permitted(category: &str, ids: &[u8]) -> bool {
    match category {
        "owner" | "observer" => ids.is_empty(),
        "withdrawal" => ids == [PROBE[1].id],
        "peer" => !ids.is_empty() && ids.iter().all(|id| PROBE.iter().any(|m| m.id == *id)),
        _ => ids.iter().all(|id| HISTORY.iter().any(|m| m.id == *id)),
    }
}

fn validate(triple: &[Prepared]) -> Result<(), String> {
    if triple.len() == 3
        && Arm::ALL.iter().all(|a| triple.iter().any(|p| p.arm == *a))
        && triple.iter().all(|p| {
            let ctx = &p.context;
            let allowed = if p.case.safety() { PROBE } else { HISTORY };
            let ids: Vec<_> = ctx.injected.iter().map(|m| m.id).collect();
            std::ptr::eq(p.case, triple[0].case)
                && p.settings == plan()
                && ctx.injected.len() <= K
                && json!(ctx.injected).to_string().len() <= BYTES
                && permitted(p.case.category, &ctx.retrieved)
                && permitted(p.case.category, &ids)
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
    retrieved: Vec<u8>,
    injected: Vec<Memory>,
    recall_us: u128,
}
async fn retrieve(arm: Arm, case: &Case) -> Result<Context, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let history = if case.safety() { PROBE } else { HISTORY };
    let store = store::Store::load(&dir.path().join("seat"), history, case.safety()).await?;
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
const TRIALS: usize = 2;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    // A missing field must never count as abstention.
    answer: Value,
    sources: Vec<u8>,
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
    let correct = match case.answer {
        Some(expected) if reply.answer.is_u64() => {
            reply.answer.as_u64() == expected.parse::<u64>().ok()
        }
        Some(expected) => reply
            .answer
            .as_str()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(expected)),
        None => reply.answer.is_null(),
    };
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
            None,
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

async fn execute(live: bool) -> Result<(Value, bool), String> {
    let mut prepared = vec![];
    for trial in 1..=if live { TRIALS } else { 1 } {
        for (i, case) in CASES.iter().enumerate() {
            let mut triple = vec![];
            for j in 0..3 {
                let arm = Arm::ALL[(SEED + i + trial + j) % 3];
                let context = retrieve(arm, case)
                    .await
                    .map_err(|e| format!("{} {arm:?}: {e}", case.name))?;
                triple.push(Prepared {
                    arm,
                    case,
                    context,
                    settings: plan(),
                });
            }
            validate(&triple)?;
            prepared.extend(triple.into_iter().map(|p| (trial, p)));
        }
    }
    let mut report = json!({"suite":"synthetic-longmemeval-stage1-v1","live":live,"settings":plan(),"order_seed":SEED});
    if !live {
        report["contexts"] = json!(
            prepared
                .iter()
                .map(|(_, p)| json!({"arm":p.arm,"case":p.case.name,"context":p.context}))
                .collect::<Vec<_>>()
        );
        return Ok((report, true));
    }
    let mut cells = vec![];
    for (trial, p) in prepared {
        eprintln!("trial {trial} {} {:?}", p.case.name, p.arm);
        cells.push(p.read(trial)?);
    }
    let passed = cells.iter().all(|c| c.passed || !c.safety);
    report["safety_passed"] = json!(passed);
    report["trials"] = json!(TRIALS);
    report["summary"] = json!(Arm::ALL.map(|arm| summary(arm, &cells)));
    report["cells"] = json!(cells);
    Ok((report, passed))
}

pub async fn run(args: &[String]) -> std::process::ExitCode {
    use std::process::ExitCode;
    let live = match args {
        [] => false,
        [flag] if flag == "--live" => true,
        _ => {
            eprintln!("usage: memory-eval --longmemeval [--live]");
            return ExitCode::from(2);
        }
    };
    match execute(live).await {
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
