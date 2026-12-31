// SPDX-License-Identifier: AGPL-3.0-only
//! Let the model find and read what its own conversation no longer shows.
//!
//! A cut replaces earlier messages with a summary and shortens tool results.
//! The journal still holds every original, so this tool searches them and
//! pages through one exactly. It reads this session alone. A result names the
//! lines it repeats, and a withdrawal of any of them removes it as a whole.
use crate::evidence;
use psys_outlets::BoxFuture;
use psys_record::{
    Begun, Entries, Sessions,
    tools::{Effect, Gone, Identity, Pending, Reopened, Tools},
};
use psys_types::{
    ActResult, Block, Entry, How, Item, Json, Seen, SessionKey, SourceRef, Tool,
    output::{LOOK_BACK as NAME, WITHDRAWN, kept},
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{BTreeSet, HashMap},
    ops::Range,
    sync::Arc,
};

/// The tool's name. Its results never enter memory or another search.
pub const LOOK_BACK: &str = NAME;
const PAGE: usize = 16 * 1024;
/// The most text of one item in one call. The runtime shows it whole.
const MOST: usize = 32 * 1024;
const MATCHES: usize = 10;
const PER_ITEM: usize = 3;
const AROUND: usize = 200;
const QUERY: usize = 500;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    seq: Option<u64>,
    #[serde(default)]
    offset: Option<u64>,
    #[serde(default)]
    limit: Option<u64>,
}

/// Add it to a new session's opening and grant only. A saved session keeps
/// the tools it opened with.
#[must_use]
pub fn tool() -> Tool {
    Tool {
        name: LOOK_BACK.into(),
        about: "Find and read the exact text of earlier parts of this conversation that a summary \
            replaced, and of tool results that were shortened. Give a query to search, or the seq \
            of a match to read that message or result. Text that is still shown needs no call."
            .into(),
        schema: Json(
            json!({"type":"object","additionalProperties":false,"properties":{
                "query":{"type":"string","minLength":1,"maxLength":QUERY,
                    "description":"A word or phrase as it stood there. Without an exact match, all its words are looked up separately."},
                "seq":{"type":"integer","minimum":1,"description":"The item to read. Leave out query."},
                "offset":{"type":"integer","minimum":0,
                    "description":"With seq, the byte to start from, such as next_offset. With query, the matches to skip."},
                "limit":{"type":"integer","minimum":1,"maximum":MOST,"description":"The most bytes to read."}
            }})
            .to_string(),
        ),
    }
}

/// Serve [`LOOK_BACK`] beside the session's other tools.
#[must_use]
pub fn wrap(tools: Arc<dyn Tools>, sessions: Sessions, key: SessionKey) -> Arc<dyn Tools> {
    crate::actions::answered_in(tools, LOOK_BACK, move |session, call| {
        // A product can hand the same tools to another session by mistake.
        if *session != key {
            return ActResult::Failed("This session has no record to look back at.".into());
        }
        let asked = match serde_json::from_str::<Arguments>(&call.args) {
            Ok(asked) => asked,
            Err(error) => {
                return ActResult::Failed(format!("invalid {LOOK_BACK} arguments: {error}"));
            }
        };
        let Ok(entries) = sessions.current(&key) else {
            return ActResult::Failed("The record of this session cannot be read now.".into());
        };
        answer(entries, &key, asked).unwrap_or_else(ActResult::Failed)
    })
}

/// Serve [`LOOK_BACK`] in a product without any other tools.
#[must_use]
pub fn alone(sessions: Sessions, key: SessionKey) -> Arc<dyn Tools> {
    wrap(Arc::new(Nothing), sessions, key)
}

struct Nothing;

impl Tools for Nothing {
    fn launch(&self, _: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async { Err("There is no such tool.".into()) })
    }

    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async { Reopened::CannotTell })
    }

    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        Box::pin(async { Effect::Unknown })
    }
}

fn answer(entries: Entries, key: &SessionKey, asked: Arguments) -> Result<ActResult, String> {
    let offset = usize::try_from(asked.offset.unwrap_or(0)).unwrap_or(usize::MAX);
    match (asked.query.as_deref().map(str::trim), asked.seq) {
        (Some(query), None) if !query.is_empty() => {
            if query.len() > QUERY * 4 {
                return Err("The query is too long. Use a short phrase.".into());
            }
            Ok(Record::new(entries, key).search(query, offset))
        }
        (None | Some(""), Some(seq)) => {
            let limit = asked
                .limit
                .map_or(PAGE, |n| usize::try_from(n).unwrap_or(MOST));
            Record::new(entries, key).read(seq, offset, limit.clamp(1, MOST))
        }
        _ => Err("Give either a query to search or the seq of one item to read.".into()),
    }
}

/// One original as the model may read it.
struct Original {
    seq: u64,
    label: String,
    text: String,
    /// Whether the next request no longer shows all of it.
    hidden: bool,
    from: Vec<SourceRef>,
}

struct Record(Vec<Original>);

impl Record {
    fn new(entries: Entries, key: &SessionKey) -> Self {
        let (mut cut, mut views) = (0, HashMap::new());
        for item in &entries.items {
            if let Entry::Shortened(s) = &item.event {
                cut = s.cut;
                views = s.views.iter().cloned().collect();
            }
        }
        let origins = entries.origins.clone();
        let trace = entries.summary_trace();
        let mut calls = HashMap::new();
        let mut all = Vec::new();
        for (at, item) in trace.originals() {
            let Some((label, text)) = content(item, &mut calls) else {
                continue;
            };
            let whole = match &item.event {
                Entry::ToolResult {
                    text, view, gaps, ..
                }
                | Entry::LateTool {
                    text, view, gaps, ..
                } => kept(views.get(&item.seq).unwrap_or(view), gaps) >= text.len(),
                _ => true,
            };
            all.push(Original {
                seq: item.seq,
                label,
                text,
                hidden: at <= cut || !whole,
                from: sources(key, item, &origins),
            });
        }
        Self(all)
    }

    fn read(&self, seq: u64, offset: usize, limit: usize) -> Result<ActResult, String> {
        // Say the same of private, withdrawn and missing items.
        let Some(item) = self.0.iter().find(|item| item.seq == seq) else {
            return Err(format!(
                "No message or result to read at seq {seq}. Search with a query to find one."
            ));
        };
        let size = item.text.len();
        if offset > size || (offset == size && size > 0) {
            return Err(format!("Item {seq} ends at byte {size}."));
        }
        let range = page(&item.text, offset, limit);
        let mut head = format!(
            "[seq {seq} | {} | bytes {}-{} of {size} | remaining: {}",
            item.label,
            range.start,
            range.end,
            size - range.end
        );
        if range.end < size {
            head.push_str(&format!(" | next_offset: {}", range.end));
        }
        Ok(ActResult::Quoted {
            text: format!("{head}]\n{}", &item.text[range]),
            from: item.from.clone(),
        })
    }

    fn search(&self, query: &str, skip: usize) -> ActResult {
        let hidden = || self.0.iter().rev().filter(|item| item.hidden);
        if hidden().next().is_none() {
            return ActResult::Completed(
                "Nothing in this conversation has been summarized or shortened yet.".into(),
            );
        }
        let phrase = Phrase::new(query);
        let words: Vec<_> = query.split_whitespace().map(Phrase::new).collect();
        let mut found = matches(hidden(), |text, from| phrase.find(text, from), skip);
        let mut loose = false;
        if found.is_empty() && skip == 0 && words.len() > 1
            || skip > 0 && words.len() > 1 && !hidden().any(|i| phrase.find(&i.text, 0).is_some())
        {
            loose = true;
            // Show the place of the longest word, which says the most.
            let main = words.iter().max_by_key(|word| word.0.len());
            let all =
                hidden().filter(|item| words.iter().all(|word| word.find(&item.text, 0).is_some()));
            found = matches(all, |text, from| main?.find(text, from), skip);
        }
        if found.is_empty() {
            return ActResult::Completed(match skip {
                0 => {
                    "No match in the earlier parts of this conversation. Try one distinctive word."
                        .into()
                }
                _ => "No more matches.".into(),
            });
        }
        let more = found.len() > MATCHES;
        found.truncate(MATCHES);
        let mut text = String::from(if loose {
            "No exact match. These items have all the words:\n"
        } else {
            ""
        });
        let mut from = BTreeSet::new();
        for (item, at, others) in &found {
            let range = around(&item.text, at);
            text.push_str(&format!(
                "[seq {} | {} | bytes {}-{} of {}{}]\n{}\n\n",
                item.seq,
                item.label,
                range.start,
                range.end,
                item.text.len(),
                if *others {
                    " | more matches in this item"
                } else {
                    ""
                },
                &item.text[range.clone()]
            ));
            from.extend(item.from.iter().cloned());
        }
        text.push_str(&format!(
            "Read one with seq and offset{}.",
            match more {
                true => format!(
                    ", or continue this search with offset {}",
                    skip.saturating_add(MATCHES)
                ),
                false => String::new(),
            }
        ));
        ActResult::Quoted {
            text,
            from: from.into_iter().collect(),
        }
    }
}

/// An item, one place in it, and whether it has places left out.
type Match<'a> = (&'a Original, Range<usize>, bool);

/// One match more than a page holds, newest item first.
fn matches<'a>(
    items: impl Iterator<Item = &'a Original>,
    find: impl Fn(&str, usize) -> Option<Range<usize>>,
    skip: usize,
) -> Vec<Match<'a>> {
    items
        .flat_map(|item| {
            let mut next = 0;
            let mut places = Vec::new();
            while places.len() <= PER_ITEM
                && let Some(at) = find(&item.text, next)
            {
                // The snippet of this place already shows any that follow closely.
                next = around(&item.text, &at).end;
                places.push(at);
            }
            let others = places.len() > PER_ITEM;
            places.truncate(PER_ITEM);
            places.into_iter().map(move |at| (item, at, others))
        })
        .skip(skip)
        .take(MATCHES + 1)
        .collect()
}

/// Text to compare without regard to case, at positions of the original.
struct Phrase(Vec<char>);

/// The same for every form of a letter. Some have two lowercase ones, such as
/// the Greek sigma, that share an uppercase one.
fn fold(c: char) -> impl Iterator<Item = char> {
    c.to_uppercase().flat_map(char::to_lowercase)
}

impl Phrase {
    fn new(text: &str) -> Self {
        Self(text.chars().flat_map(fold).collect())
    }

    /// The first match that starts at or after `from`, a character boundary.
    fn find(&self, text: &str, from: usize) -> Option<Range<usize>> {
        let first = *self.0.first()?;
        let rest = text.get(from..)?;
        rest.char_indices().find_map(|(at, c)| {
            if c != first && fold(c).next() != Some(first) {
                return None;
            }
            let start = from + at;
            let mut wanted = self.0.iter().copied().peekable();
            for (at, c) in text[start..].char_indices() {
                for lower in fold(c) {
                    // The phrase may end inside a character with several.
                    if let Some(next) = wanted.peek() {
                        if *next != lower {
                            return None;
                        }
                        wanted.next();
                    }
                }
                if wanted.peek().is_none() {
                    return Some(start..start + at + c.len_utf8());
                }
            }
            None
        })
    }
}

/// Whole characters from `offset`, at least one. Reading on at the end of each
/// range returns every byte exactly once.
fn page(text: &str, offset: usize, limit: usize) -> Range<usize> {
    let start = text.floor_char_boundary(offset);
    let end = text.floor_char_boundary(start.saturating_add(limit));
    if end > start {
        start..end
    } else {
        start..text.ceil_char_boundary((start + 1).min(text.len()))
    }
}

fn around(text: &str, at: &Range<usize>) -> Range<usize> {
    text.ceil_char_boundary(at.start.saturating_sub(AROUND))
        ..text.floor_char_boundary(at.end.saturating_add(AROUND))
}

fn outcome(how: How) -> &'static str {
    match how {
        How::Done => "",
        How::Failed => ", failed",
        How::Blocked => ", blocked",
        How::Cut => ", stopped",
        How::Unknown => ", outcome unknown",
    }
}

/// What to call an item and its text. `calls` names the tool of each open call.
/// Leave out this tool's own calls and results, which only repeat other items.
fn content(item: &Item, calls: &mut HashMap<String, String>) -> Option<(String, String)> {
    let result = |calls: &mut HashMap<String, String>, id: &str| {
        calls.remove(id).unwrap_or_else(|| "tool".into())
    };
    let (label, text) = match &item.event {
        Entry::Words(words) => ("user message".into(), words.text.clone()),
        // The trace holds no other note. Check again where it leaves the record.
        Entry::Note(_, note) if note.seen == Seen::Everyone => ("note".into(), note.text.clone()),
        Entry::Answer { answer, .. } => {
            let mut parts = Vec::new();
            for block in &answer.blocks {
                match block {
                    Block::Text(text) if !text.is_empty() => parts.push(text.clone()),
                    Block::Call { id, tool, args, .. } => {
                        calls.insert(id.clone(), tool.clone());
                        if tool != LOOK_BACK {
                            parts.push(format!("[called {tool} {}]", args.0));
                        }
                    }
                    _ => {}
                }
            }
            ("your message".into(), parts.join("\n"))
        }
        Entry::ToolResult {
            id,
            text,
            how,
            from,
            ..
        }
        | Entry::LateTool {
            id,
            text,
            how,
            from,
            ..
        } => {
            let tool = result(calls, id);
            if tool == LOOK_BACK || !from.is_empty() {
                return None;
            }
            (format!("{tool} result{}", outcome(*how)), text.clone())
        }
        Entry::ChildSettled(child) => (
            format!("{} result", result(calls, &child.call_id)),
            child.result.clone(),
        ),
        _ => return None,
    };
    (!text.is_empty() && text != WITHDRAWN).then_some((label, text))
}

/// The lines whose withdrawal removes a copy of this item.
fn sources(key: &SessionKey, item: &Item, origins: &[(u64, SessionKey)]) -> Vec<SourceRef> {
    let line = evidence::source(key, item, origins);
    let mut from = match &item.event {
        // Each block of an answer is a line of its own.
        Entry::Answer { answer, .. } => {
            let id = line.id.strip_suffix('0').unwrap_or(&line.id);
            (0..answer.blocks.len())
                .map(|part| SourceRef {
                    id: format!("{id}{part}"),
                    revision: line.revision,
                })
                .collect()
        }
        _ => vec![line],
    };
    if let Entry::Note(_, note) = &item.event {
        from.extend(note.from.iter().cloned());
    }
    from
}

#[cfg(test)]
mod tests;
