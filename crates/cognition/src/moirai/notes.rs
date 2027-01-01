// SPDX-License-Identifier: AGPL-3.0-only

use crate::mind::{
    claim::Layer,
    workspace::{Withdrawn, WorkspaceScope},
};
use psys_outlets::{
    BoxFuture, Owner,
    commit::RecordReader,
    outlets::{
        Cx, Declaration, Ended, EndedIn, Heard, HeardIn, Look, Note, Opening, OpeningIn, Outlet,
        Plug, PlugError, Plugs, Required, Seen, Shortening, ShorteningIn, SourceRef,
    },
    past::Past,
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

const INVALIDATION: &str = "The identified fact no longer holds.";

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    const STOP_WORDS: &[&str] = &[
        "a",
        "an",
        "and",
        "are",
        "as",
        "at",
        "be",
        "for",
        "from",
        "i",
        "in",
        "is",
        "it",
        "my",
        "of",
        "on",
        "or",
        "that",
        "the",
        "this",
        "to",
        "was",
        "we",
        "with",
        "you",
        "그",
        "그리고",
        "나",
        "나는",
        "내",
        "내가",
        "너",
        "이",
        "저",
        "저는",
        "제",
        "제가",
    ];
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .filter(|word| !STOP_WORDS.contains(&word.as_str()))
        .map(|mut word| {
            // Use the same key for both sides even when Korean particles differ.
            let mut chars = word.chars();
            if let (Some('가'..='힣'), Some('가'..='힣')) = (chars.next(), chars.next()) {
                word.truncate(word.len() - chars.as_str().len());
            }
            word
        })
}

#[derive(Default)]
struct Session {
    epoch: u64,
    said: HashMap<FactId, super::FactPlace>,
    invalidated: HashSet<FactId>,
}

pub(crate) const OPENING: &str = "moirai.opening";
pub(crate) const HEARD: &str = "moirai.heard";
pub(crate) const SHORTENING: &str = "moirai.shortening";
/// The most characters of lasting memories kept beside a summary.
pub(crate) const KEPT_CHARS: usize = 8_000;

/// Declare the recall plugs already registered here: the run stops when one
/// stays unavailable, and what it heard is recalled evidence. A lookup marks
/// its facts as delivered when it returns, so it follows other required plugs.
/// The host must run the Moirai worker and report its progress.
pub fn require(plugs: &mut Plugs) {
    let required = Required::engine("Moirai").order(1).with_worker();
    if plugs.opening.iter().any(|plug| plug.name() == OPENING) {
        plugs.require(OPENING, required.clone());
    }
    if plugs.heard.iter().any(|plug| plug.name() == HEARD) {
        let declaration = Declaration {
            required: Some(required),
            recalls: true,
        };
        plugs.declare(HEARD, declaration);
    }
}

type Sessions = HashMap<(Owner, String), Arc<Mutex<Session>>>;

/// Clone for the separate outlet boxes so opening and heard share one index.
#[derive(Clone)]
pub struct Recall {
    seat: Arc<dyn RecordReader>,
    sessions: Arc<Mutex<Sessions>>,
    past: Option<Arc<dyn Past>>,
    workspace: Option<WorkspaceScope>,
    withdrawn: Option<Arc<Withdrawn>>,
}

impl Recall {
    pub fn new(seat: Arc<dyn RecordReader>) -> Self {
        Self {
            seat,
            sessions: Arc::default(),
            past: None,
            workspace: None,
            withdrawn: None,
        }
    }

    /// Leave out facts that quote a message deleted from these conversations.
    pub fn with_past(mut self, past: Arc<dyn Past>) -> Self {
        self.past = Some(past);
        self
    }

    /// Recall only facts told in this workspace or saved as personal.
    pub fn with_workspace(mut self, scope: WorkspaceScope) -> Self {
        self.workspace = Some(scope);
        self
    }

    /// Leave out facts told in a message whose rule the person withdrew. See
    /// [`Engine::with_withdrawn`](crate::mind::engine::Engine::with_withdrawn).
    pub fn with_withdrawn(
        self,
        withdrew: impl Fn(&SourceRef) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.leaving_out(Arc::new(withdrew))
    }

    pub(crate) fn leaving_out(mut self, withdrew: Arc<Withdrawn>) -> Self {
        self.withdrawn = Some(withdrew);
        self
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
        let mut said = HashMap::new();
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
                && let Some(position) = body["position"].as_u64()
            {
                invalidated.insert((seq, position as usize));
            } else if body["kind"] == "moirai"
                && !note.from.is_empty()
                && let Ok(ids) = serde_json::from_value::<Vec<FactId>>(body["ids"].take())
                && body["facts"]
                    .as_array()
                    .is_some_and(|v| v.len() == ids.len())
            {
                for (i, id) in ids.into_iter().enumerate() {
                    if let Some(place) = super::FactPlace::from_fact(id.0, &body["facts"][i]) {
                        said.insert(id, place);
                    }
                }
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
        Ok(self
            .prepare(owner, session, heard, cx, None)
            .await?
            .map_or_else(Vec::new, |delivery| delivery.publish(cx)))
    }

    /// `limit` is the space shared with another recall in the same answer.
    pub(crate) async fn prepare(
        &self,
        owner: &Owner,
        session: &str,
        heard: Option<&str>,
        cx: &Cx,
        limit: Option<usize>,
    ) -> Result<Option<Delivery>, PlugError> {
        let combined = limit.is_some();
        if stopped(cx) {
            return Ok(None);
        }
        let query = heard.map(|s| words(s).collect::<HashSet<_>>());
        let index = self.session(owner, session);
        let epoch = index.lock().unwrap_or_else(PoisonError::into_inner).epoch;
        let records = super::records(self.seat.as_ref(), owner)
            .await
            .map_err(|e| PlugError(e.0))?;
        if stopped(cx) {
            return Ok(None);
        }
        // Receipts outlive the correcting record. Read them after the live rows.
        let mut replaced: Vec<_> = super::finished(self.seat.as_ref(), owner)
            .await
            .map_err(|e| PlugError(e.0))?
            .iter()
            .filter_map(super::told::replaced)
            .collect();
        replaced.extend(super::drawing::approved_ranges(&records).map_err(|e| PlugError(e.0))?);
        // A fact repeats the words of its line, so it goes with them.
        let gone: HashSet<_> = match &self.past {
            None => HashSet::new(),
            Some(past) => {
                let lines: HashSet<_> = records
                    .iter()
                    .filter(|row| row.proposal.kind == "memory")
                    .flat_map(|row| &row.proposal.made_from)
                    .cloned()
                    .collect();
                let lines: Vec<_> = lines.into_iter().collect();
                let gone = past.gone(owner, &lines).await;
                gone.map_err(|e| PlugError(e.0))?.into_iter().collect()
            }
        };
        // Facts name the line they quote. Settle their origin before the lock.
        let local = match &self.workspace {
            None => None,
            Some(scope) => {
                let lines = records.iter().flat_map(|row| &row.proposal.made_from);
                let local = scope
                    .local(owner, lines.map(|source| source.id.clone()).collect())
                    .await
                    .map_err(|e| PlugError(e.0))?;
                Some(local)
            }
        };
        let obsolete = |p: &super::FactPlace| {
            replaced
                .iter()
                .any(|(line, start, end)| p.line == *line && p.start < *end && *start < p.end)
        };
        let state = index.lock().unwrap_or_else(PoisonError::into_inner);
        if state.epoch != epoch || stopped(cx) {
            return Ok(None);
        }

        let mut notes = Vec::new();
        let mut invalidated = Vec::new();
        let mut budget = limit.unwrap_or(Heard::MAX_CHARS);
        if heard.is_some() {
            let pending: BTreeSet<_> = state
                .said
                .iter()
                .filter_map(|(id, place)| {
                    (obsolete(place) && !state.invalidated.contains(id)).then_some(*id)
                })
                .collect();
            for (seq, position) in pending {
                if stopped(cx) {
                    return Ok(None);
                }
                let text =
                    json!({"kind":"moirai.invalidation","seq":seq,"position":position,"text":INVALIDATION}).to_string();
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
                invalidated.push((seq, position));
            }
        }

        let mut ids = Vec::new();
        let mut places = Vec::new();
        let mut from = Vec::new();
        let mut packed = Vec::new();
        let mut covered = Vec::new();
        let mut chars = json!({"kind":"moirai","facts":[],"ids":[]})
            .to_string()
            .len();
        'records: for record in records.into_iter().rev() {
            let proposal = record.proposal;
            if record.owner != *owner || proposal.kind != "memory" || proposal.made_from.is_empty()
            {
                continue;
            }
            let Ok(body) = serde_json::from_str::<Value>(&proposal.body.0) else {
                continue;
            };
            let Some(facts) = body["facts"].as_array() else {
                continue;
            };
            let personal = super::told::layer(&body) == Layer::Personal;
            let mut cover = |place: &super::FactPlace| {
                if combined
                    && let Some(source) = proposal.made_from.iter().find(|r| r.id == place.line)
                {
                    covered.push((source.clone(), place.start, place.end));
                }
            };
            // Consume dependencies only when the first fact from this record fits.
            let mut sources = proposal
                .made_from
                .iter()
                .cloned()
                .chain(std::iter::once_with(|| SourceRef {
                    id: format!("record:{}", record.seq),
                    revision: 1,
                }));
            for (position, fact) in facts.iter().enumerate() {
                if stopped(cx) {
                    return Ok(None);
                }
                let id = (record.seq, position);
                let Some(place) = super::FactPlace::from_fact(record.seq, fact) else {
                    continue;
                };
                if !personal && local.as_ref().is_some_and(|l| !l.contains(&place.line)) {
                    continue;
                }
                let told = proposal.made_from.iter().find(|r| r.id == place.line);
                if let (Some(withdrew), Some(line)) = (&self.withdrawn, told)
                    && withdrew(line)
                {
                    continue;
                }
                if told.is_some_and(|line| gone.contains(line)) {
                    continue;
                }
                // Never reintroduce a corrected quote or repeat a delivered
                // fact through the other recall path, even when this note is full.
                if state.said.contains_key(&id) || obsolete(&place) {
                    cover(&place);
                    continue;
                }
                if packed.len() == MAX_FACTS {
                    continue;
                }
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
                    || fact.as_object().is_none_or(|fields| fields.len() != 7)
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
                cover(&place);
                places.push(place);
                for source in sources.by_ref() {
                    if !from.contains(&source) {
                        from.push(source);
                    }
                }
                if !combined && packed.len() == MAX_FACTS {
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
        drop(state);
        Ok(Some(Delivery {
            index,
            epoch,
            ids,
            places,
            invalidated,
            notes,
            covered,
            replaced,
        }))
    }
}

// Only suppress the facts once all contributions to this outlet succeeded.
pub(crate) struct Delivery {
    index: Arc<Mutex<Session>>,
    epoch: u64,
    ids: Vec<FactId>,
    places: Vec<super::FactPlace>,
    invalidated: Vec<FactId>,
    pub notes: Vec<Note>,
    pub covered: Vec<(SourceRef, usize, usize)>,
    pub replaced: Vec<(String, usize, usize)>,
}

impl Delivery {
    pub fn publish(self, cx: &Cx) -> Vec<Note> {
        let Self {
            index,
            epoch,
            ids,
            places,
            invalidated,
            notes,
            ..
        } = self;
        let mut state = index.lock().unwrap_or_else(PoisonError::into_inner);
        if state.epoch != epoch
            || stopped(cx)
            || ids.iter().any(|id| state.said.contains_key(id))
            || invalidated.iter().any(|id| state.invalidated.contains(id))
        {
            return vec![];
        }
        state.said.extend(ids.iter().copied().zip(places));
        state.invalidated.extend(invalidated.iter().copied());
        if stopped(cx) {
            for id in ids {
                state.said.remove(&id);
            }
            for seq in invalidated {
                state.invalidated.remove(&seq);
            }
            return vec![];
        }
        notes
    }
}

impl Plug<Opening> for Recall {
    fn name(&self) -> &str {
        OPENING
    }

    fn at<'a>(
        &'a self,
        input: &'a OpeningIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(self.notes(&input.owner, &input.session, None, cx))
    }
}

/// A cut takes the opening facts out of the request. Select the standing ones
/// again from the records, so a corrected or withdrawn one does not return.
impl Plug<Shortening> for Recall {
    fn name(&self) -> &str {
        SHORTENING
    }

    fn at<'a>(
        &'a self,
        input: &'a ShorteningIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            self.restore(&input.owner, &input.session, &[]);
            Ok(self
                .prepare(&input.owner, &input.session, None, cx, Some(KEPT_CHARS))
                .await?
                .map_or_else(Vec::new, |delivery| delivery.publish(cx)))
        })
    }
}

impl Plug<Heard> for Recall {
    fn name(&self) -> &str {
        HEARD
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

#[cfg(test)]
mod tests {
    use super::{HashSet, words};

    fn matches(query: &str, fact: &str) -> bool {
        let terms: HashSet<_> = words(query).collect();
        words(fact).any(|word| terms.contains(&word))
    }

    #[test]
    fn matches_two_initial_hangul_syllables_or_exact_english_words() {
        assert!(matches("서울에서?", "서울로"));
        assert!(matches("커피", "커피를"));
        assert!(matches("I prefer TEA", "the tea."));
    }

    #[test]
    fn ignores_common_words_and_unrelated_prefixes() {
        assert!(!matches("I saw the moon", "i heard THE rain"));
        assert!(!matches("저는 서울", "저는 서점"));
        assert!(!matches("서울", "남서울"));
        assert!(!matches("tea", "team"));
    }
}
