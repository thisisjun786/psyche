// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1

use psyche_outlets::{
    BoxFuture, Owner,
    commit::Commit,
    outlets::{
        Cx, Ended, EndedIn, Heard, HeardIn, Look, Note, Opening, OpeningIn, Outlet, Plug,
        PlugError, Seen,
    },
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
};

const MAX_FACTS: usize = 6;
const FACT_CHARS: usize = 2_400;
const NOTE_CHARS: usize = 9_000;

fn stopped(cx: &Cx) -> bool {
    cx.now >= cx.deadline || cx.cancel.is_cancelled()
}

// The committed record sequence and original position survive filtering and replay.
type FactId = (u64, usize);

fn replaced_seq(key: &str) -> Option<u64> {
    let (seq, line) = key.strip_prefix("replace/")?.split_once('/')?;
    if line.trim().is_empty() || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    seq.parse().ok()
}

const INVALIDATION: &str = "What was noted for this record no longer holds.";

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

#[derive(Default)]
struct Session {
    epoch: u64,
    said: HashSet<FactId>,
    invalidated: HashSet<u64>,
}

type Sessions = HashMap<(Owner, String), Arc<Mutex<Session>>>;

/// Clone for the separate outlet boxes so opening and heard share one index.
#[derive(Clone)]
pub struct Recall {
    seat: Arc<dyn Commit>,
    sessions: Arc<Mutex<Sessions>>,
}

impl Recall {
    pub fn new(seat: Arc<dyn Commit>) -> Self {
        Self {
            seat,
            sessions: Arc::default(),
        }
    }

    fn session(&self, owner: &Owner, session: &str) -> Arc<Mutex<Session>> {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry((owner.clone(), session.into()))
            .or_default()
            .clone()
    }

    /// Supply the retained notes for this owner and session after replay or withdrawal.
    pub fn restore(&self, owner: &Owner, session: &str, notes: &[Note]) {
        let mut said = HashSet::new();
        let mut invalidated = HashSet::new();
        for note in notes {
            if note.seen != Seen::ModelOnly {
                continue;
            }
            let Ok(mut body) = serde_json::from_str::<Value>(&note.text) else {
                continue;
            };
            if body["kind"] == "moirai.invalidation"
                && body["text"] == INVALIDATION
                && let Some(seq) = body["seq"].as_u64()
            {
                invalidated.insert(seq);
            } else if body["kind"] == "moirai"
                && !note.from.is_empty()
                && let Ok(ids) = serde_json::from_value::<Vec<FactId>>(body["ids"].take())
                && body["facts"]
                    .as_array()
                    .is_some_and(|v| v.len() == ids.len())
            {
                said.extend(ids);
            }
        }
        let index = self.session(owner, session);
        let mut state = index.lock().unwrap_or_else(PoisonError::into_inner);
        state.epoch += 1;
        state.said = said;
        state.invalidated = invalidated;
    }

    async fn notes(
        &self,
        owner: &Owner,
        session: &str,
        heard: Option<&str>,
        cx: &Cx,
    ) -> Result<Vec<Note>, PlugError> {
        if stopped(cx) {
            return Ok(vec![]);
        }
        let query = heard.map(|s| words(s).collect::<HashSet<_>>());
        let index = self.session(owner, session);
        let epoch = index.lock().unwrap_or_else(PoisonError::into_inner).epoch;
        let records = super::records(self.seat.as_ref(), owner)
            .await
            .map_err(|e| PlugError(e.0))?;
        if stopped(cx) {
            return Ok(vec![]);
        }
        // Receipts outlive the correcting record. Read them after the live rows.
        let replaced: HashSet<_> = super::finished(self.seat.as_ref(), owner)
            .await
            .map_err(|e| PlugError(e.0))?
            .into_iter()
            .filter_map(|key| replaced_seq(&key.0))
            .collect();
        let mut state = index.lock().unwrap_or_else(PoisonError::into_inner);
        if state.epoch != epoch || stopped(cx) {
            return Ok(vec![]);
        }

        let mut notes = Vec::new();
        let mut invalidated = Vec::new();
        let mut budget = Heard::MAX_CHARS;
        if heard.is_some() {
            let pending: BTreeSet<_> = state
                .said
                .iter()
                .map(|&(seq, _)| seq)
                .filter(|seq| replaced.contains(seq) && !state.invalidated.contains(seq))
                .collect();
            for seq in pending {
                if stopped(cx) {
                    return Ok(vec![]);
                }
                let text =
                    json!({"kind":"moirai.invalidation","seq":seq,"text":INVALIDATION}).to_string();
                let Some(left) = budget.checked_sub(text.len()) else {
                    break;
                };
                budget = left;
                let from = records
                    .binary_search_by_key(&seq, |row| row.seq)
                    .map(|i| records[i].proposal.made_from.clone())
                    .unwrap_or_default();
                notes.push(Note {
                    text,
                    from,
                    seen: Seen::ModelOnly,
                });
                invalidated.push(seq);
            }
        }

        let mut ids = Vec::new();
        let mut from = Vec::new();
        let mut packed = Vec::new();
        let mut chars = json!({"kind":"moirai","facts":[],"ids":[]})
            .to_string()
            .len();
        'records: for record in records.into_iter().rev() {
            let proposal = record.proposal;
            if replaced.contains(&record.seq)
                || record.owner != *owner
                || proposal.kind != "memory"
                || proposal.made_from.is_empty()
            {
                continue;
            }
            let Ok(body) = serde_json::from_str::<Value>(&proposal.body.0) else {
                continue;
            };
            let Some(facts) = body["facts"].as_array() else {
                continue;
            };
            for (position, fact) in facts.iter().enumerate() {
                if stopped(cx) {
                    return Ok(vec![]);
                }
                let id = (record.seq, position);
                let (Some(date), Some(text), Some(quote), Some(standing)) = (
                    fact["date"].as_str(),
                    fact["text"].as_str(),
                    fact["quote"].as_str(),
                    fact["standing"].as_bool(),
                ) else {
                    continue;
                };
                if date.trim().is_empty()
                    || text.trim().is_empty()
                    || !fact["message"].is_string()
                    || fact.as_object().is_none_or(|fields| fields.len() != 5)
                    || state.said.contains(&id)
                {
                    continue;
                }
                let matches = match &query {
                    None => standing,
                    Some(terms) => words(text).chain(words(quote)).any(|w| terms.contains(&w)),
                };
                if !matches {
                    continue;
                }
                let size = fact.to_string().chars().count();
                // One separator in each array after the first pair.
                let next =
                    chars + size + json!(id).to_string().len() + 2 * usize::from(!ids.is_empty());
                if size > FACT_CHARS || next > NOTE_CHARS.min(budget) {
                    continue;
                }
                chars = next;
                packed.push(fact.clone());
                ids.push(id);
                for source in &proposal.made_from {
                    if !from.contains(source) {
                        from.push(source.clone());
                    }
                }
                if packed.len() == MAX_FACTS {
                    break 'records;
                }
            }
        }
        if !packed.is_empty() {
            notes.insert(
                0,
                Note {
                    text: json!({"kind":"moirai","facts":packed,"ids":ids}).to_string(),
                    from,
                    seen: Seen::ModelOnly,
                },
            );
        }
        // No await after taking the session lock. Undo only this attempt's additions.
        state.said.extend(ids.iter().copied());
        state.invalidated.extend(invalidated.iter().copied());
        if stopped(cx) {
            for id in ids {
                state.said.remove(&id);
            }
            for seq in invalidated {
                state.invalidated.remove(&seq);
            }
            return Ok(vec![]);
        }
        Ok(notes)
    }
}

impl Plug<Opening> for Recall {
    fn name(&self) -> &str {
        "moirai.opening"
    }

    fn at<'a>(
        &'a self,
        input: &'a OpeningIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(self.notes(&input.owner, &input.session, None, cx))
    }
}

impl Plug<Heard> for Recall {
    fn name(&self) -> &str {
        "moirai.heard"
    }

    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(self.notes(&input.owner, &input.session, Some(&input.words), cx))
    }
}

impl Plug<Ended> for Recall {
    fn name(&self) -> &str {
        "moirai.ended"
    }

    fn at<'a>(&'a self, input: &'a EndedIn, cx: &'a Cx) -> BoxFuture<'a, Result<Look, PlugError>> {
        Box::pin(async move {
            Ok(if input.session.is_some() && !stopped(cx) {
                Look::Soon
            } else {
                Look::Nothing
            })
        })
    }
}
