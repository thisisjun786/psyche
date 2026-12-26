// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! The replaceable drawing method. Only this adapter splits drawing across
//! the driver's request, shortening and answer callbacks.
use super::{ENGINE, Material, Moirai, Shortening, VERSION, part_key};
use psyche_outlets::{
    At, BoxFuture, Json, Owner,
    commit::{Proposal, Step},
    run::{Asked, Lane, Limits, Private, Runs, Shape, Todo, Worker, WorkerError},
};
use serde_json::{Value, json};

mod journal;
pub(super) use journal::approved_ranges;
mod rules;
pub(super) use rules::plain;

fn proposal(step: &Step, at: At, kind: &str, body: Value) -> Proposal {
    Proposal {
        kind: kind.into(),
        at,
        body: Json(body.to_string()),
        made_from: step.basis.clone(),
    }
}

fn prepare(
    worker: &Moirai,
    material: Material,
    replaced: &[(String, usize, usize)],
) -> Result<Todo, WorkerError> {
    let Material {
        mut step,
        at,
        draft,
        stretch,
        memories,
        range,
    } = material;
    let mut seen = std::collections::HashSet::new();
    if stretch
        .lines
        .iter()
        .any(|line| !plain(&line.source.id, 128) || !seen.insert(&line.source.id))
    {
        let refused = proposal(&step, at, "give_up", json!({}));
        return Ok(Todo::Ready(step, refused));
    }
    if stretch.lines.is_empty() {
        let mut empty = proposal(&step, at, "memory", json!({"facts":[]}));
        empty.made_from.clear();
        return Ok(Todo::Ready(step, empty));
    }
    let verify = draft.is_some();
    let stage = if verify { "verify" } else { "draw" };
    // The seat rechecks every exposed source at claim and commit, including
    // context the model did not quote. Only quotations support stored facts.
    step.basis
        .extend(stretch.lines.iter().flat_map(super::sources).cloned());
    let mut input = journal::bundle(stretch, &memories, replaced)?;
    input["range"] = json!(range);
    input["step"] = json!(step.key.0);
    input["at"] = json!(at.0);
    if let Some(row) = draft {
        let mut draft: Value = serde_json::from_str(&row.proposal.body.0)
            .map_err(|_| WorkerError("invalid recorded draft".into()))?;
        // A word-free selection can survive withdrawal only after verification
        // commits. Until then its draft must still stand.
        if draft["facts"]
            .as_array()
            .is_some_and(|facts| facts.iter().any(|f| f.get("replaces").is_some()))
        {
            input["draw"] = json!(row.key.0);
            step.basis.push(psyche_outlets::outlets::SourceRef {
                id: format!("record:{}", row.seq),
                revision: 1,
            });
        }
        if let Some(unread) = draft["unread"].as_array() {
            input["lines"]
                .as_array_mut()
                .ok_or_else(|| WorkerError("missing lines".into()))?
                .retain(|l| !unread.contains(&l["id"]));
        }
        draft
            .as_object_mut()
            .ok_or_else(|| WorkerError("invalid draft".into()))?
            .remove("unread");
        input["draft"] = draft;
    }
    let mut run = Private {
        owner: step.owner.clone(),
        label: format!("moirai.{stage}"),
        lane: Lane(format!("moirai/{stage}/{VERSION}")),
        model: worker.model.clone(),
        effort: worker.effort.clone(),
        instructions: rules::instructions(verify),
        input: input.to_string(),
        looks: Vec::new(),
        shape: Shape {
            name: format!("moirai_{stage}"),
            schema: Json(rules::schema(verify).to_string()),
            tries: 3,
        },
        urgency: worker.urgency,
        limits: Limits {
            turns: 3,
            retries: 2,
            deaths: 3,
            all_deaths: 3,
            ms: 90_000,
        },
    };
    journal::configure(&mut run, verify);
    // A deferred TooLong reply already asked for the smaller request.
    // Do that here under next's awaited check, even on an asynchronous seat.
    if step.key.0.starts_with("retry/")
        && let Some(smaller) = worker.reduce(&step, &run, input)
    {
        run = smaller;
    }
    Ok(Todo::Ask(step, Runs::one(run)))
}

fn material(step: &Step, asked: &Private) -> Option<Value> {
    let source = step.basis.first()?;
    let data: Value = serde_json::from_str(&asked.input).ok()?;
    let stage = if data.get("draft").is_some() {
        "verify"
    } else {
        "draw"
    };
    let range: Vec<String> = serde_json::from_value(data["range"].clone()).ok()?;
    let base = part_key(stage, source, &range);
    let key = step
        .key
        .0
        .strip_prefix("retry/")
        .and_then(|s| s.split_once('/'))
        .map_or(step.key.0.as_str(), |(_, key)| key);
    (step.owner == asked.owner
        && step.engine == ENGINE
        && key == base.0
        && data["step"] == step.key.0
        && data["at"].is_u64())
    .then_some(data)
}

fn draw(step: &Step, input: &Value, answer: &Json) -> Result<Proposal, WorkerError> {
    let value =
        serde_json::from_str(&answer.0).map_err(|_| WorkerError("invalid answer".into()))?;
    journal::checked(step, input, value)
}

impl Worker for Moirai {
    fn name(&self) -> &str {
        ENGINE
    }

    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        _now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            let done = super::finished(self.seat.as_ref(), owner).await?;
            let memories = super::records(self.seat.as_ref(), owner).await?;
            if let Some(todo) = journal::settle_corrections(&memories, &done)? {
                if let Todo::Ready(step, proposal) = &todo
                    && proposal.kind == "memory"
                {
                    let mut batch = step.basis.clone();
                    batch.extend_from_slice(&proposal.made_from);
                    if !self
                        .seat
                        .fallen(&batch)
                        .await
                        .map_err(|_| WorkerError("publication check unavailable".into()))?
                        .is_empty()
                    {
                        return Err(WorkerError("publication withdrawn during read".into()));
                    }
                }
                return Ok(Some(todo));
            }
            let mut replaced = approved_ranges(&memories)?;
            replaced.extend(done.iter().filter_map(super::told::replaced));
            self.oldest(owner, &done, memories)
                .await?
                .map(|m| prepare(self, m, &replaced))
                .transpose()
        })
    }

    fn read(&self, step: &Step, asked: &[Asked<'_>]) -> Result<Proposal, WorkerError> {
        let [Asked { run, answer }] = asked else {
            return Err(WorkerError("expected one answered request".into()));
        };
        let input = material(step, run).ok_or_else(|| WorkerError("wrong source".into()))?;
        #[cfg(test)]
        if std::env::var_os("MOIRAI_TEST_PAIR").is_some() {
            return pair::draw(step, &input);
        }
        draw(step, &input, answer)
    }

    fn shorter(&self, step: &Step, asked: &Private) -> Option<Private> {
        use std::task::{Context, Poll, Waker};
        let input = material(step, asked)?;
        if step.key.0.starts_with("retry/") {
            return None;
        }
        // Never block the driver's executor. A stale claim will be refused
        // by commit. An uncertain check needs another asynchronous next.
        match self
            .seat
            .fallen(&step.basis)
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(Ok(gone)) if gone.is_empty() => {}
            Poll::Ready(Ok(_)) => return None,
            Poll::Pending | Poll::Ready(Err(_)) => {
                self.shortened
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(step.owner.clone(), (step.key.clone(), Shortening::Deferred));
                return None;
            }
        }
        self.reduce(step, asked, input)
    }

    fn give_up(&self, step: &Step) -> Proposal {
        let pending = self
            .shortened
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut body = json!({});
        if let Some((key, outcome)) = pending.get(&step.owner)
            && *key == step.key
        {
            match outcome {
                Shortening::Unread(unread) => body["unread"] = json!(unread),
                Shortening::Deferred => {
                    let mut receipt = proposal(step, At(0), "defer", body);
                    receipt.made_from.clear();
                    return receipt;
                }
            }
        }
        let mut receipt = proposal(step, At(0), "give_up", body);
        receipt.made_from.truncate(1);
        receipt
    }
}

impl Moirai {
    fn reduce(&self, step: &Step, asked: &Private, mut input: Value) -> Option<Private> {
        let mut messages = input["lines"].take();
        let messages = messages.as_array_mut()?;
        if messages.len() < 2 {
            return None;
        }
        if let Some(draft) = input.get("draft") {
            let facts = draft["facts"].as_array()?;
            let before = messages.len();
            messages.retain(|line| {
                facts.iter().any(|f| {
                    f["message"] == line["id"]
                        || (f.get("replaces").is_some() && line["by"] == "note")
                })
            });
            if messages.len() == before || messages.is_empty() {
                return None;
            }
        } else {
            let mut unread: Vec<String> = input
                .get("unread")
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()
                .ok()?
                .unwrap_or_default();
            for line in messages.drain(..messages.len() / 2) {
                unread.push(line["id"].as_str()?.to_owned());
            }
            input["unread"] = json!(unread);
            self.shortened
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    step.owner.clone(),
                    (step.key.clone(), Shortening::Unread(unread)),
                );
        }
        input["lines"] = json!(messages);
        let mut run = asked.clone();
        run.input = input.to_string();
        Some(run)
    }
}

#[cfg(test)]
mod pair {
    use super::*;
    use std::process::Command;

    // This alternative asks separately about each sentence. It consumes no
    // response from the ordinary drawing method, even on recovery.
    fn scripted_call(message: &Value, draft: Option<&Value>) -> Value {
        if let Some(facts) = draft {
            return Value::Bool(
                facts.as_array().unwrap().iter().any(|fact| {
                    fact["message"] == message["id"] && fact["quote"] == message["text"]
                }),
            );
        }
        json!({"message":message["id"],"date":message["date"],"quote":message["text"],
            "text":message["text"],"standing":message["text"].as_str().unwrap().contains("prefer")})
    }

    pub(super) fn draw(step: &Step, input: &Value) -> Result<Proposal, WorkerError> {
        let messages = input["lines"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        let draft = input.get("draft").map(|d| &d["facts"]);
        let replies: Vec<_> = messages.iter().map(|m| scripted_call(m, draft)).collect();
        let body = if draft.is_some() {
            let selected: Vec<_> = (0..messages.len())
                .zip(replies)
                .filter_map(|(index, yes)| (yes == true).then_some(index))
                .collect();
            json!({"keep":selected})
        } else {
            json!({"facts":replies})
        };
        let checked = journal::checked(step, input, body)?;
        let facts: Value = serde_json::from_str(&checked.body.0).unwrap();
        assert_eq!(facts["facts"].as_array().unwrap().len(), 2);
        Ok(checked)
    }

    #[test]
    fn restart_with_two_scripted_calls_instead() {
        let (_, module) = module_path!().split_once("::").unwrap();
        let root = module.strip_suffix("drawing::pair").unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .arg(format!("{root}crash::"))
            .env("MOIRAI_TEST_PAIR", "yes")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && log.contains("restart_at_each_boundary ... ok"),
            "{log}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
