// SPDX-License-Identifier: AGPL-3.0-only

use crate::mind::{
    claim::Layer,
    korean::stem,
    workspace::{Withdrawn, WorkspaceScope},
};
use psys_outlets::{
    BoxFuture, Owner,
    commit::{Record, RecordReader},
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
        .flat_map(|word| {
            let mut keys = conjugated(&word);
            keys.push(key(&word).to_owned());
            keys
        })
}

/// More keys for a Korean verb whose ending has grown into its stem. 태어났어 is
/// also 태어나, 태어난 and 태어날, and 기다려요 and 기다렸어 are also 기다리. Nouns
/// keep to their own key, because 김민준 must not become 김민주. What a noun
/// that only looks like a verb adds, like 강아 for 강아지, is no word.
fn conjugated(word: &str) -> Vec<String> {
    const VOWELS: u32 = 21;
    const FINALS: u32 = 28;
    // What can follow a stem. 기 and 자 also end 비행기 and 소비자.
    const AFTER_VOWEL: &[&str] = &[
        "고", "다", "며", "면", "지", "던", "니", "네", "는", "려고", "려면", "세요", "셔", "셨",
        "시는",
    ];
    const AFTER_CONSONANT: &[&str] = &["고", "다", "던", "네", "는", "면", "지만", "지는", "습니"];
    for (place, (at, c)) in word.char_indices().enumerate().skip(1) {
        // `verbless` knows the forms of 하다 and 있다.
        if !matches!(c, '가'..='힣') || "하해했한할합함있없겠".contains(c) {
            continue;
        }
        let rest = &word[at + c.len_utf8()..];
        let starts = |ends: &[&str]| ends.iter().any(|end| rest.starts_with(end));
        let last = (c as u32 - '가' as u32) % FINALS;
        let open = c as u32 - last;
        let vowel = (open - '가' as u32) / FINALS % VOWELS;
        // ㅕ comes from ㅣ, ㅘ from ㅗ and ㅝ from ㅜ.
        let full = match vowel {
            6 => open + (20 - 6) * FINALS,
            9 | 14 => open - FINALS,
            _ => open,
        };
        // ㅏ, ㅐ, ㅓ, ㅔ, ㅕ, ㅘ and ㅝ end a verb before 요. 김민주요 is a name.
        let spoken = matches!(vowel, 0 | 1 | 4 | 5 | 6 | 9 | 14);
        let sure = match last {
            // 기다려, 배워 and 돌아와. 고양이와 only adds a word that does not exist.
            0 if rest.is_empty() => matches!(vowel, 6 | 14) || c == '와',
            0 => {
                spoken
                    && ["요", "서", "도", "야", "줘", "주"]
                        .iter()
                        .any(|end| rest.starts_with(end))
            }
            4 => starts(&["다", "데"]),
            8 => starts(&["게", "까", "래", "지"]),
            17 => starts(&["니"]),
            20 => true,
            _ => false,
        };
        let stem = match last {
            // 거주지 is not 거주.
            0 if rest == "지" && matches!(vowel, 8 | 13) => false,
            0 => starts(AFTER_VOWEL),
            4 | 17 | 20 => false,
            _ => starts(AFTER_CONSONANT),
        };
        if !sure && !stem {
            continue;
        }
        let head = &word[..at];
        let with = |code: u32| char::from_u32(code).map(|c| format!("{head}{c}"));
        let mut keys = Vec::new();
        if last == 8 || (stem && last != 0) {
            // 만들고 is also 만들어.
            let stem = format!("{head}{c}");
            keys.extend([format!("{stem}어"), format!("{stem}아"), stem]);
        }
        if sure || last == 0 {
            keys.extend([open, full].into_iter().filter_map(with));
        }
        // 지난 is mostly no verb, so a short one goes without these.
        if sure && place > 1 {
            keys.extend([full + 4, full + 8].into_iter().filter_map(with));
        }
        // 만들었어 and 만들어요 are also 만들.
        if sure && "어었아았".contains(c) && place > 1 {
            keys.push(head.to_owned());
        }
        return keys;
    }
    Vec::new()
}

/// The same key for a Korean word whatever particle or ending follows it, and
/// another one for another word: 사과를 is 사과 but 사과문 is not. English
/// words are their own key.
fn key(word: &str) -> &str {
    let bare = stem(verbless(word));
    // A particle can follow such an ending: 금요일이었던가.
    stem(verbless(bare))
}

/// A Korean word without the ending of a verb: 좋아해 and 좋아하는 are 좋아, and
/// 금요일이야 is 금요일이. What is left has at least two syllables.
fn verbless(word: &str) -> &str {
    /// Nouns that only end like 결혼한 and 결혼할.
    const NOUNS: &[&str] = &[
        "기한",
        "제한",
        "권한",
        "상한",
        "하한",
        "최대한",
        "최소한",
        "역할",
        "분할",
    ];
    /// What can follow each form of 하다. 지하철 has none of it.
    const DO: &[(char, &[&str])] = &[
        (
            '하',
            &[
                "다", "고", "는", "며", "면", "지", "자", "던", "려", "게", "기", "니", "네", "세",
                "시", "여", "였",
            ],
        ),
        ('해', &["", "서", "요", "도", "줘", "주", "야"]),
        (
            '했',
            &["", "다", "어", "던", "는", "지", "고", "으", "습", "네"],
        ),
        ('한', &["", "다", "데"]),
        ('할', &["", "게", "까", "래", "수", "지"]),
        ('합', &["니"]),
        ('함', &[""]),
    ];
    const ENDINGS: &[&str] = &[
        "었습니다",
        "았습니다",
        "였습니다",
        "었어요",
        "았어요",
        "였어요",
        "입니다",
        "에요",
        "예요",
        "었다",
        "았다",
        "였다",
        "었어",
        "았어",
        "였어",
        "었던",
        "았던",
        "였던",
        "인데",
        "야",
    ];
    let long =
        |stem: &str| stem.chars().count() > 1 && stem.ends_with(|c| matches!(c, '가'..='힣'));
    if NOUNS.iter().any(|noun| word.ends_with(noun)) {
        return word;
    }
    for (at, c) in word.char_indices() {
        let rest = &word[at + c.len_utf8()..];
        // 재미있는 and 재미있어 are 재미있.
        if matches!(c, '있' | '없') && long(&word[..at]) {
            return &word[..at + c.len_utf8()];
        }
        let follows = |ends: &[&str]| {
            ends.iter().any(|end| {
                if end.is_empty() {
                    rest.is_empty()
                } else {
                    rest.starts_with(end)
                }
            })
        };
        if long(&word[..at]) && DO.iter().any(|(form, ends)| *form == c && follows(ends)) {
            return &word[..at];
        }
    }
    // Only the last syllable, so that 고양이다 stays a cat.
    let cut = ENDINGS
        .iter()
        .find_map(|end| word.strip_suffix(end))
        .or_else(|| word.strip_suffix('다').filter(|rest| rest.ends_with('이')));
    cut.filter(|rest| long(rest)).unwrap_or(word)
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
        // What each correction says, for a reader who has to tell which part of
        // a longer sentence it corrects. Forgotten words say nothing.
        let corrections: Vec<_> = (replaced.iter())
            .map(|change| (change.clone(), correcting(change, &records, &gone)))
            .collect();
        let obsolete = |p: &super::FactPlace| {
            replaced
                .iter()
                .any(|change| change.covers(&p.line, p.start, p.end))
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
            corrections,
        }))
    }
}

/// The words of a correction. A direct one holds them under its own key. Any
/// other names only its line, which can have been quoted more than once.
/// Forgotten words say nothing.
fn correcting(change: &super::Replaced, records: &[Record], gone: &HashSet<SourceRef>) -> String {
    let key = super::told::replacement_key(&change.line, change.start, change.end, &change.by);
    let rows = || {
        records.iter().filter(|row| {
            let sources = &row.proposal.made_from;
            row.proposal.kind == "memory"
                && (sources.iter()).any(|s| s.id == change.by && !gone.contains(s))
        })
    };
    let quotes = |row: &Record| -> Vec<String> {
        let body = serde_json::from_str::<Value>(&row.proposal.body.0).unwrap_or_default();
        (body["facts"].as_array().into_iter().flatten())
            .filter(|fact| fact["message"] == change.by)
            .filter_map(|fact| fact["quote"].as_str().map(str::to_owned))
            .collect()
    };
    let said = match rows().find(|row| row.key == key) {
        Some(row) => quotes(row),
        None => rows().flat_map(quotes).collect(),
    };
    // The same words kept twice are still one statement.
    let mut distinct: Vec<String> = Vec::new();
    for quote in said {
        if !distinct.iter().any(|kept| kept.contains(&quote)) {
            distinct.retain(|kept| !quote.contains(kept.as_str()));
            distinct.push(quote);
        }
    }
    distinct.join("\n")
}

pub(crate) type Correction = (super::Replaced, String);

// Only suppress the facts once all contributions to this outlet succeeded.
pub(crate) struct Delivery {
    index: Arc<Mutex<Session>>,
    epoch: u64,
    ids: Vec<FactId>,
    places: Vec<super::FactPlace>,
    invalidated: Vec<FactId>,
    pub notes: Vec<Note>,
    pub covered: Vec<(SourceRef, usize, usize)>,
    /// The words taken back, each with the words that correct them.
    pub corrections: Vec<Correction>,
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
    fn a_korean_verb_is_the_same_in_every_form() {
        for forms in [
            "기다려 기다려요 기다려서 기다렸어 기다렸습니다 기다렸는데 기다린다 기다립니다 기다리고 \
             기다리면 기다리는 기다리지 기다리던 기다리니 기다리세요 기다릴게 기다릴까",
            "가르쳐 가르쳐요 가르쳤어 가르친다 가르칩니다 가르치고 가르치는 가르치지만",
            "태어나 태어나요 태어났어 태어났습니다 태어난다 태어나고 태어나면 태어나는",
            "돌아와 돌아와요 돌아왔어 돌아온다 돌아옵니다 돌아오고 돌아오는 돌아오면",
            "마셔 마셔요 마셨어 마신다 마십니다 마시고 마시는 마시면 마시지",
            "만나 만나요 만났어 만난다 만납니다 만나고 만나는 만나면",
            "배워 배워요 배웠어 배운다 배웁니다 배우고 배우는 배우면",
            "만들어 만들어요 만들었어 만들었습니다 만들고 만들면 만들지 만들지만 만들게",
            "좋아 좋아요",
            "운동해 운동해요 운동했어 운동한다 운동합니다 운동하고 운동하는 운동한 운동할",
        ] {
            let forms: Vec<_> = forms.split_whitespace().collect();
            for query in &forms {
                for fact in &forms {
                    assert!(matches(query, fact), "{query} / {fact}");
                }
            }
        }
        for (form, verb) in [
            ("기다린", "기다려"),
            ("기다릴", "기다립니다"),
            ("태어난", "태어났어"),
        ] {
            assert!(matches(form, verb), "{form} / {verb}");
        }
    }

    #[test]
    fn matches_korean_words_with_any_ending_or_exact_english_words() {
        assert!(matches("서울에서?", "서울로"));
        assert!(matches("커피", "커피를"));
        for (query, fact) in [
            ("사과 좋아해?", "사과를 산다"),
            ("좋아하는 음식", "국수를 좋아한다"),
            ("싫어하는 게 뭐야", "오이를 싫어해요"),
            ("운동 언제 해", "매일 운동했어"),
            ("마감이 언제였지", "마감은 금요일이야."),
            ("금요일에 뭐 해", "마감은 금요일이었어요"),
            ("고양이 이름", "그건 고양이다"),
            ("고속도로에서", "고속도로를 탄다"),
            ("만들었던 것", "빵을 만들었다"),
            ("결혼한 날짜가 언제야?", "나는 2020년에 결혼했어."),
            ("운동할 시간", "아침마다 운동했어"),
            ("언제 태어난 거야", "1990년에 태어났어"),
            ("태어나는 날", "1990년에 태어났습니다"),
            ("오래 기다린 버스", "버스를 기다렸어"),
            ("돌아온 날", "집에 돌아왔다"),
            ("재미있는 영화", "그 책은 재미있어"),
        ] {
            assert!(matches(query, fact), "{query} / {fact}");
        }
        for (query, fact) in [
            ("김민준", "김민주"),
            ("김민준", "김민주요"),
            ("일본", "일본어"),
            ("거주", "거주지"),
            ("소비", "소비자"),
            ("비행", "비행기"),
            ("사과", "사과문이다"),
            ("지난 주", "시간이 지나요"),
            ("결혼식", "결혼했어"),
            ("유통기", "유통기한"),
            ("최대", "최대한"),
        ] {
            assert!(!matches(query, fact), "{query} / {fact}");
        }
        assert!(matches("I prefer TEA", "the tea."));
    }

    #[test]
    fn ignores_common_words_and_unrelated_prefixes() {
        assert!(!matches("I saw the moon", "i heard THE rain"));
        assert!(!matches("저는 서울", "저는 서점"));
        assert!(!matches("서울", "남서울"));
        // Words that only begin alike.
        for (query, fact) in [
            ("사과", "사과문을 썼다"),
            ("사과는", "사과문은 길다"),
            ("고속", "고속도로를 탄다"),
            ("강원", "강원도에 산다"),
            ("스페인", "스페인어를 배운다"),
            ("지하", "지하철을 탄다"),
            ("유통", "유통기한이 지났다"),
            ("대학", "대학원에 간다"),
        ] {
            assert!(!matches(query, fact), "{query} / {fact}");
        }
        assert!(!matches("tea", "team"));
    }
}
