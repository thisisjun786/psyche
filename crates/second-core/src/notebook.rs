// SPDX-License-Identifier: AGPL-3.0-only
//! This product's own memory. It copies facts out of ended turns, word for
//! word, and offers the ones that share a word with a new message.
use crate::step;
use psyche_outlets::{
    BoxFuture,
    commit::RecordReader,
    outlets::{Cx, Heard, HeardIn, Plug, PlugError},
    past::{By, Past, What},
    run::{Asked, Runs, Todo, Worker, WorkerError},
};
use psyche_types::{
    At, CallKind, Json, Note, Owner, Private, Proposal, Seen, SourceRef, Step, StepKey, Unsure,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::HashSet, sync::Arc};

pub const NAME: &str = "notebook";
pub const FACT: &str = "notebook_fact";
pub const RECALL: &str = "notebook.recall";
pub const INSTRUCTIONS: &str = "Copy lasting facts the person states about themselves. Quote each one exactly from the numbered line. Return an empty list if there is none.";

#[derive(Serialize, Deserialize)]
struct Fact {
    text: String,
    at: u64,
}

#[derive(Deserialize)]
struct Found {
    facts: Vec<Quote>,
}

#[derive(Deserialize)]
struct Quote {
    line: usize,
    quote: String,
}

#[derive(Clone)]
pub struct Notebook {
    seat: Arc<dyn RecordReader>,
    past: Arc<dyn Past>,
    model: String,
}

impl Notebook {
    pub fn new(seat: Arc<dyn RecordReader>, past: Arc<dyn Past>, model: String) -> Self {
        Self { seat, past, model }
    }

    /// # Errors
    /// Fails if the seat cannot be read or holds a record this engine cannot read.
    pub async fn facts(&self, owner: &Owner) -> Result<Vec<(SourceRef, String)>, Unsure> {
        let records = step::records(self.seat.as_ref(), NAME, owner).await?;
        let read = |record: psyche_types::Record| {
            serde_json::from_str::<Fact>(&record.proposal.body.0)
                .map(|fact| (step::record_source(&record), fact.text))
                .map_err(|_| Unsure("unreadable notebook record".into()))
        };
        records.into_iter().map(read).collect()
    }
}

/// What the person said in one ended turn, and where each line stands.
type Said = Vec<(SourceRef, At, String)>;

fn said(lines: Vec<psyche_outlets::past::Line>) -> Said {
    lines
        .into_iter()
        .filter_map(|line| match line.what {
            What::Said {
                by: By::Person,
                text,
            } => Some((line.source, line.at, text)),
            _ => None,
        })
        .collect()
}

/// The numbered lines as the model saw them. The number is the position, so
/// it also finds the source in `Step::basis`.
#[derive(Serialize, Deserialize)]
struct Page {
    at: u64,
    lines: Vec<String>,
}

fn page(run: &Private) -> Option<Page> {
    serde_json::from_str(&run.input).ok()
}

impl Worker for Notebook {
    fn name(&self) -> &str {
        NAME
    }

    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        _: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            let (seen, done) = step::done(self.seat.as_ref(), NAME, owner).await?;
            for (source, _) in self.past.ended(owner).await.map_err(step::failed)? {
                let key = StepKey(format!("{}@{}", source.id, source.revision));
                if done.contains(&key) {
                    continue;
                }
                let stretch = self.past.stretch(owner, &source).await;
                let Some(stretch) = stretch.map_err(step::failed)? else {
                    continue;
                };
                let said = said(stretch.lines);
                let step = Step {
                    engine: NAME.into(),
                    owner: owner.clone(),
                    key,
                    basis: said.iter().map(|(source, ..)| source.clone()).collect(),
                    seen: Some(seen),
                };
                let Some((_, at, _)) = said.first() else {
                    return Ok(Some(Todo::Ready(step, Vec::new())));
                };
                let page = Page {
                    at: at.0,
                    lines: said.into_iter().map(|(.., text)| text).collect(),
                };
                let input = serde_json::to_string(&page).map_err(|e| WorkerError(e.to_string()))?;
                let schema = json!({
                    "type": "object",
                    "properties": {"facts": {"type": "array", "items": {
                        "type": "object",
                        "properties": {
                            "line": {"type": "integer"},
                            "quote": {"type": "string"},
                        },
                        "required": ["line", "quote"],
                        "additionalProperties": false,
                    }}},
                    "required": ["facts"],
                    "additionalProperties": false,
                });
                let run = step::ask(
                    (NAME, CallKind::Extract),
                    owner,
                    &self.model,
                    INSTRUCTIONS,
                    schema,
                    input,
                );
                return Ok(Some(Todo::Ask(step, Runs::one(run))));
            }
            Ok(None)
        })
    }

    fn read(&self, step: &Step, asked: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        let wrong = || WorkerError("unreadable facts".into());
        let [asked] = asked else { return Err(wrong()) };
        let page = page(asked.run).ok_or_else(wrong)?;
        let found: Found = serde_json::from_str(&asked.answer.0).map_err(|_| wrong())?;
        found
            .facts
            .into_iter()
            .map(|Quote { line, quote }| {
                // A fact the person did not say word for word is not one.
                let text = page.lines.get(line).ok_or_else(wrong)?;
                let source = step.basis.get(line).ok_or_else(wrong)?;
                if quote.trim().is_empty() || !text.contains(&quote) {
                    return Err(wrong());
                }
                let fact = Fact {
                    text: quote,
                    at: page.at,
                };
                Ok(Proposal {
                    kind: FACT.into(),
                    at: At(page.at),
                    body: Json(serde_json::to_string(&fact).map_err(|_| wrong())?),
                    made_from: vec![source.clone()],
                })
            })
            .collect()
    }

    fn shorter(&self, _: &Step, asked: &Private) -> Option<Private> {
        let mut page = page(asked)?;
        page.lines.pop()?;
        if page.lines.is_empty() {
            return None;
        }
        let input = serde_json::to_string(&page).ok()?;
        Some(Private {
            input,
            ..asked.clone()
        })
    }

    fn give_up(&self, _: &Step) -> Vec<Proposal> {
        Vec::new()
    }
}

fn words(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() > 3)
        .map(str::to_lowercase)
        .collect()
}

impl Plug<Heard> for Notebook {
    fn name(&self) -> &str {
        RECALL
    }

    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            let facts = self.facts(&input.owner).await.map_err(|e| PlugError(e.0))?;
            let heard = words(&input.words);
            let close = facts
                .into_iter()
                .filter(|(_, text)| !words(text).is_disjoint(&heard));
            Ok(close
                .map(|(source, text)| Note {
                    text: format!("The person said earlier: {text}"),
                    from: vec![source],
                    seen: Seen::ModelOnly,
                })
                .collect())
        })
    }
}
