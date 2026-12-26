// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Project original evidence from ended runs. Only a stretch changes revision
//! when a source falls. A surviving line retains its original identity.
use crate::Sessions;
use psyche_outlets::{
    BoxFuture,
    past::{By, Line, Past, Stretch, What},
};
use psyche_types::*;
use std::collections::HashMap;

pub(super) fn withdrawals(items: &[Item]) -> HashMap<SourceRef, u64> {
    let mut fallen = HashMap::new();
    for item in items {
        if let Entry::Withdrawn { source } = &item.event {
            fallen.entry(source.clone()).or_insert(item.seq);
        }
    }
    fallen
}

/// Keep human-readable Responses messages without exposing opaque reasoning.
pub(super) fn visible(answer: &mut Answer) {
    let mut blocks = Vec::new();
    for block in std::mem::take(&mut answer.blocks) {
        match block {
            Block::Opaque { provider, raw, .. } => {
                if provider == Format::Responses.name()
                    && let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw.0)
                    && value["type"] == "message"
                    && value["role"] == "assistant"
                    && let Some(parts) = value["content"].as_array()
                {
                    for part in parts {
                        if part["type"] == "output_text"
                            && let Some(text) = part["text"].as_str()
                        {
                            blocks.push(Block::Text(text.to_owned()));
                        }
                    }
                }
            }
            other => blocks.push(other),
        }
    }
    answer.blocks = blocks;
}

fn stretches(key: &SessionKey, items: Vec<Item>) -> Result<Vec<(Stretch, At)>, Unsure> {
    let fallen = withdrawals(&items);
    let mut runs = HashMap::new();
    let mut calls = HashMap::new();
    let mut ends = HashMap::new();
    let session = crate::identity(key).to_string();
    for item in items {
        let run = item.run;
        let stretch = runs.entry(run).or_insert_with(|| Stretch {
            source: SourceRef {
                id: format!("run/{session}/{}", run.0),
                revision: 1,
            },
            session: key.name.clone(),
            lines: vec![],
        });
        let mut add = |part: usize, what: What| {
            let source = SourceRef {
                id: format!("line/{session}/{}/{part}", item.seq),
                revision: item.revision,
            };
            let dependencies = match &what {
                What::Noted { from, .. } => from.as_slice(),
                _ => &[],
            };
            if let Some(seq) = dependencies
                .iter()
                .chain([&source])
                .filter_map(|s| fallen.get(s))
                .min()
            {
                stretch.source.revision = stretch.source.revision.max(seq.saturating_add(1));
            } else {
                stretch.lines.push(Line {
                    source,
                    at: item.at,
                    what,
                });
            }
        };
        let mut result = |id: String, how: How, text: String| -> Result<(), Unsure> {
            let (tool, args) = calls
                .remove(&id)
                .ok_or_else(|| Unsure("missing original call".into()))?;
            add(
                0,
                What::Did {
                    tool,
                    args,
                    how,
                    text,
                },
            );
            Ok(())
        };
        match item.event {
            Entry::Words(m) => add(
                0,
                What::Said {
                    by: By::Person,
                    text: m.text,
                },
            ),
            Entry::Note(plug, n) => add(
                0,
                What::Noted {
                    plug,
                    text: n.text,
                    from: n.from,
                },
            ),
            Entry::Answer { mut answer, .. } => {
                visible(&mut answer);
                for (i, block) in answer.blocks.into_iter().enumerate() {
                    match block {
                        Block::Text(text) => add(
                            i,
                            What::Said {
                                by: By::Agent,
                                text,
                            },
                        ),
                        Block::Call { id, tool, args, .. } if answer.end == Some(Stop::Calls) => {
                            calls.insert(id, (tool, args));
                        }
                        _ => {}
                    }
                }
            }
            Entry::ToolResult { id, text, how, .. } | Entry::LateTool { id, text, how, .. } => {
                result(id, how, text)?
            }
            Entry::ChildSettled(child) => {
                let how = match child.how {
                    ChildHow::Done => How::Done,
                    ChildHow::Failed => How::Failed,
                    ChildHow::Cut => How::Cut,
                    ChildHow::Unknown => How::Unknown,
                    ChildHow::Blocked => How::Blocked,
                };
                result(child.call_id, how, child.result)?;
            }
            Entry::Ended { .. } => {
                ends.insert(run, item.at);
            }
            _ => {}
        }
    }
    Ok(runs
        .into_iter()
        .filter_map(|(run, s)| ends.get(&run).map(|at| (s, *at)))
        .collect())
}

impl Sessions {
    fn read_past(&self, owner: &Owner) -> Result<Vec<(Stretch, At)>, Unsure> {
        let mut history = Vec::new();
        let error = |e| Unsure(format!("cannot read session: {e:?}"));
        for key in self.keys(owner).map_err(error)? {
            history.extend(stretches(&key, self.items(&key).map_err(error)?)?);
        }
        history.sort_by(|(a, t), (b, u)| t.cmp(u).then_with(|| a.source.cmp(&b.source)));
        Ok(history)
    }
}

impl Past for Sessions {
    fn ended<'a>(
        &'a self,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async move {
            Ok(self
                .read_past(owner)?
                .into_iter()
                .map(|(s, at)| (s.source, at))
                .collect())
        })
    }
    fn stretch<'a>(
        &'a self,
        owner: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move {
            Ok(self
                .read_past(owner)?
                .into_iter()
                .map(|(s, _)| s)
                .find(|s| &s.source == source))
        })
    }
}
