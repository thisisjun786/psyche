// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! The replaceable drawing method. Only this adapter splits drawing across
//! the driver's request, shortening and answer callbacks.
use super::{ENGINE, Material, Moirai, VERSION, part_key};
use psyche_outlets::{
    At, BoxFuture, Json, Owner,
    commit::{Proposal, Step},
    run::{Asked, Lane, Limits, Private, Runs, Shape, Todo, Worker, WorkerError},
};
use serde_json::{Value, json};

mod journal;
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
        step,
        at,
        recovering,
        draft,
        stretch,
        memories,
        range,
    } = material;
    if stretch
        .lines
        .iter()
        .any(|line| !plain(&line.source.id, 128))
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
    let mut input = journal::bundle(stretch, &memories, replaced)?;
    input["range"] = json!(range);
    if recovering {
        input["recovering"] = json!(true);
    }
    input["step"] = json!(step.key.0);
    input["at"] = json!(at.0);
    if let Some(body) = draft {
        let mut draft: Value = serde_json::from_str(&body.0)
            .map_err(|_| WorkerError("invalid recorded draft".into()))?;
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
    Ok(Todo::Ask(step, Runs::one(run)))
}

fn material(step: &Step, asked: &Private) -> Option<Value> {
    let [source] = step.basis.as_slice() else {
        return None;
    };
    let data: Value = serde_json::from_str(&asked.input).ok()?;
    let stage = if data.get("draft").is_some() {
        "verify"
    } else {
        "draw"
    };
    let range: Vec<String> = serde_json::from_value(data["range"].clone()).ok()?;
    (step.owner == asked.owner
        && step.engine == ENGINE
        && step.key == part_key(stage, source, &range)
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
            if let Some(todo) = journal::replacement(&memories, &done)? {
                return Ok(Some(todo));
            }
            let replaced: Vec<_> = done.iter().filter_map(super::told::replaced).collect();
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
        let mut input = material(step, asked)?;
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
            let mut unread = input["unread"].as_array().cloned().unwrap_or_default();
            unread.extend(
                messages
                    .drain(..messages.len() / 2)
                    .map(|l| l["id"].clone()),
            );
            input["unread"] = json!(unread);
        }
        input["lines"] = json!(messages);
        let mut run = asked.clone();
        run.input = input.to_string();
        Some(run)
    }

    fn give_up(&self, step: &Step) -> Proposal {
        proposal(step, At(0), "give_up", json!({}))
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
