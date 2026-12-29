// SPDX-License-Identifier: AGPL-3.0-only
use crate::{Client, embedding::Measured, index, ingest::Depth, report, seat::Seat};
use anyhow::{Result, anyhow, ensure};
use futures_util::{StreamExt, stream::FuturesUnordered};
use psyche_cognition::mind::{
    authority::{Role, publish_past},
    concept::Concept,
    engine::{Engine, NAME, kind},
    page::Page,
    period::{Duplicate, Period},
    ports::View,
    reading::Reading,
    recall::MemoryView,
};
use psyche_outlets::{
    At,
    commit::{Claim, Claimed, Commit, Committed, Proposal, RecordReader, Refusal, Step, Unsure},
    run::{Asked, Todo, Worker},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

fn now() -> At {
    At(SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX))
}

fn storage(_: Unsure) -> anyhow::Error {
    anyhow!("worker seat unavailable")
}

fn stage(step: &Step) -> &str {
    let mut parts = step.key.0.split('/');
    match parts.next() {
        Some("think") => parts.nth(1).unwrap_or("think"),
        Some(name) => name,
        None => "worker",
    }
}

struct Progress<'a> {
    space: &'a str,
    start: Instant,
    steps: u64,
    claims: u64,
    thought: Value,
    form_ms: Option<u128>,
    pending: Value,
}

impl Progress<'_> {
    fn emit(&self, phase: &str, client: &Client) {
        eprintln!(
            "{}",
            json!({"event":"progress","space":self.space,"stage":phase,
            "steps_done":self.steps,"claims":self.claims,"requests":client.report()["attempts"],
            "elapsed_ms":self.start.elapsed().as_millis()})
        );
    }

    fn defer(&mut self, seat: &Seat, step: &Step) -> Result<()> {
        if step.key.0.starts_with("think/") {
            let name = stage(step);
            let key = format!("think/1/{name}/{:x}", Sha256::digest(step.key.0.as_bytes()));
            report::thought(&mut self.thought, step, true, &[]);
            self.thought[name]["pending"]
                .as_array_mut()
                .unwrap()
                .push(json!(key));
            self.pending["thought"]
                .as_array_mut()
                .unwrap()
                .push(json!(key));
        } else {
            let ledger = seat.lock().map_err(storage)?;
            let ids: Vec<_> = ledger
                .lines()?
                .into_iter()
                .filter(|(l, done)| !done && step.basis.iter().any(|r| r.id == l.source.id))
                .map(|(l, _)| l.source.id)
                .collect();
            self.pending["extraction"]
                .as_array_mut()
                .unwrap()
                .push(json!(ids));
        }
        Ok(())
    }
}

fn step(todo: &Todo) -> &Step {
    match todo {
        Todo::Ask(step, _) | Todo::Ready(step, _) => step,
    }
}

// Changed can also mean that a source revision is unavailable. Only
// reselect automatically if the shared ledger actually advanced.
async fn advanced(seat: &Seat, seen: Option<u64>) -> Result<bool> {
    Ok(!seat
        .done(NAME, &seat.owner, seen.unwrap_or_default(), 1)
        .await
        .map_err(storage)?
        .is_empty())
}

async fn request(
    seat: &Seat,
    engine: &Engine,
    client: &Client,
    todo: Todo,
    assigned: Instant,
    claimed: Claimed,
) -> Result<(Claim, bool, Option<Vec<Proposal>>)> {
    let claim = match claimed {
        Claimed::Yours(c) => c,
        Claimed::GiveUp(c) => return Ok((c, false, None)),
        _ => anyhow::bail!("engine step unavailable"),
    };
    match todo {
        Todo::Ready(_, records) => Ok((claim, false, Some(records))),
        Todo::Ask(step, runs) => {
            ensure!(runs.others.is_empty(), "unexpected multi-request step");
            ensure!(
                seat.fallen(&step.basis).await.map_err(storage)?.is_empty(),
                "withdrawn worker input"
            );
            let run = &*runs.first;
            let records = client
                .validated(stage(&step), run, assigned, |answer| {
                    engine
                        .read(
                            &step,
                            &[Asked {
                                run,
                                answer: &answer,
                            }],
                        )
                        .ok()
                })
                .await;
            Ok((claim, true, records))
        }
    }
}

/// How long an answer may wait for one comparison.
const COMPARE_WITHIN: Duration = Duration::from_secs(20);

/// Compare the one pair a search showed as two possible states of the same
/// thing, and keep the verdict. Without a usable reply in time nothing is
/// written and the search stands as it is.
pub async fn compare(
    seat: &Seat,
    engine: &Engine,
    client: &Client,
    pair: (u64, u64),
) -> Result<bool> {
    engine.notice(&seat.owner, pair);
    let todo = engine
        .adjudicate(&seat.owner)
        .await
        .map_err(|_| anyhow!("comparison selection failed"))?;
    let Some(Todo::Ask(step, runs)) = todo else {
        return Ok(false);
    };
    let writer = Role::Past.writer(seat, &seat.owner);
    let Claimed::Yours(claim) = writer
        .claim(step.clone(), now(), 900_000, u8::MAX)
        .await
        .map_err(storage)?
    else {
        return Ok(false);
    };
    let run = &*runs.first;
    let read = |answer| {
        let asked = [Asked {
            run,
            answer: &answer,
        }];
        engine.read(&step, &asked).ok()
    };
    let asking = client.validated("compare", run, Instant::now(), read);
    let Ok(Some(records)) = tokio::time::timeout(COMPARE_WITHIN, asking).await else {
        seat.release(claim).await.map_err(storage)?;
        return Ok(false);
    };
    let done = publish_past(seat, claim, records, now(), 900_000, u8::MAX)
        .await
        .map_err(storage)?;
    Ok(matches!(done, Committed::Written(_)))
}

pub async fn run(
    seat: &Arc<Seat>,
    client: &Client,
    space: &str,
    depth: Depth,
    width: usize,
) -> Result<Value> {
    let no_think = depth == Depth::Extract;
    let start = Instant::now();
    let after = seat.lock().map_err(storage)?.mark()?.record;
    let mut progress = Progress {
        space,
        start,
        steps: 0,
        claims: 0,
        form_ms: None,
        thought: if no_think { Value::Null } else { json!({}) },
        pending: json!({"extraction":[],"thought":[]}),
    };
    progress.emit("start", client);
    let pg = std::env::var_os(index::DATABASE).is_some();
    let embed = if pg || (!no_think && index::Models::settings(&crate::home()?).provisioned()) {
        let embed = index::shared_embed().await?.clone();
        index::bind(&*seat.lock().map_err(storage)?, embed.as_ref())?;
        Some(embed)
    } else {
        None
    };
    let view: Arc<dyn View> = match &embed {
        Some(model) => index::view(model.as_ref()).await?.into(),
        None => Arc::new(MemoryView::default()),
    };
    let mut engine = seat.engine(view, client.model().into());
    let measured = embed.map(|model| Arc::new(Measured::new(model)));
    if let Some(embed) = &measured {
        engine = engine.with_embed(embed.clone());
    }
    if !no_think {
        engine = engine
            .with_thought(Arc::new(Duplicate))
            .with_thought(Arc::new(Concept::default()))
            .with_thought(Arc::new(Reading))
            .with_thought(Arc::new(Page));
    }
    if depth == Depth::Compare {
        engine = engine.with_thought(Arc::new(Period));
    }
    let mut blocked = HashSet::new();
    let mut active = HashSet::new();
    let mut answers = FuturesUnordered::new();
    let mut ready_us = 0;
    let mut commit_us = 0;
    let missing_vectors = loop {
        let selecting = Instant::now();
        let (batch, followed) = engine
            .ready_excluding(&seat.owner, width + active.len() + blocked.len(), &blocked)
            .await
            .map_err(|_| anyhow!("engine selection failed"))?;
        let selection_us = selecting.elapsed().as_micros();
        ready_us += selection_us;
        let todo = batch
            .into_iter()
            .filter(|t| !blocked.contains(&step(t).key) && !active.contains(&step(t).key))
            .collect::<Vec<_>>();
        let vacant = width - active.len();
        if let Some(first) = todo.first() {
            let phase = stage(step(first));
            if phase != "form" {
                progress
                    .form_ms
                    .get_or_insert_with(|| start.elapsed().as_millis());
            }
            progress.emit(phase, client);
        }
        eprintln!(
            "{}",
            json!({"event":"window","space":space,"at_ms":now().0,
            "ready_us":selection_us,"active":active.len(),"ready":todo.iter()
                .filter(|t| matches!(t, Todo::Ask(..))).map(|t|stage(step(t))).collect::<Vec<_>>()})
        );
        let mut reselect = false;
        for t in todo.into_iter().take(vacant) {
            // Claim the whole selection before a ready sibling can advance
            // the shared cursor. Model requests still run concurrently.
            let claimed = Role::Past
                .writer(seat.as_ref(), &seat.owner)
                .claim(step(&t).clone(), now(), 900_000, u8::MAX)
                .await
                .map_err(storage)?;
            if matches!(claimed, Claimed::Already)
                || (matches!(claimed, Claimed::No(Refusal::Changed))
                    && advanced(seat, step(&t).seen).await?)
            {
                reselect = true;
                break;
            }
            ensure!(active.insert(step(&t).key.clone()), "duplicate engine step");
            answers.push(request(seat, &engine, client, t, Instant::now(), claimed));
        }
        if reselect && answers.is_empty() {
            continue;
        }
        let Some(answer) = answers.next().await else {
            break followed.missing_vectors;
        };
        let (claim, asked, records) = answer?;
        let step = claim.step();
        active.remove(&step.key);
        let Some(records) = records else {
            progress.defer(seat, step)?;
            blocked.insert(step.key.clone());
            seat.release(claim).await.map_err(storage)?;
            continue;
        };
        let count = records.iter().filter(|p| p.kind == kind::CLAIM).count();
        let phase = stage(step).to_owned();
        let seen = step.seen;
        let mut thought = progress.thought.clone();
        report::thought(&mut thought, step, asked, &records);
        let committing = Instant::now();
        let result = publish_past(seat.as_ref(), claim, records, now(), 900_000, u8::MAX)
            .await
            .map_err(storage)?;
        commit_us += committing.elapsed().as_micros();
        match result {
            Committed::Written(_) => progress.thought = thought,
            Committed::Already(_) => continue,
            Committed::Refused(Refusal::Changed) if advanced(seat, seen).await? => continue,
            _ => anyhow::bail!("step not committed"),
        }
        progress.steps += 1;
        progress.claims += u64::try_from(count)?;
        progress.emit(&phase, client);
    };
    let (late, failed) = measured.as_ref().map_or((0, 0), |m| m.counts());
    let pending =
        progress.pending["thought"] != json!([]) || progress.pending["extraction"] != json!([]);
    progress.emit(if pending { "pending" } else { "done" }, client);
    let coverage = report::reports(&*seat.lock().map_err(storage)?, after)?;
    Ok(
        json!({"form_ms":progress.form_ms.unwrap_or_else(||start.elapsed().as_millis()),
        "coverage":coverage,"thought":progress.thought,"pending":progress.pending,"vectors":measured.is_some(),
        "embed_late":late,"embed_failed":failed,"missing_vectors":missing_vectors,
        "ready_us":ready_us,"commit_us":commit_us}),
    )
}
