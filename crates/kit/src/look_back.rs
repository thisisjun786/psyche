// SPDX-License-Identifier: AGPL-3.0-only
//! Let the model find and read what its own conversation no longer shows.
//!
//! A cut replaces earlier messages with a summary and shortens tool results.
//! The journal still holds every original, so this tool searches them and
//! pages through one exactly. It reads this session alone. A result names the
//! lines it repeats, and a withdrawal of any of them removes it as a whole.
//!
//! Every request carries each page again. A page that is still shown is not
//! repeated, and a result that was shortened a moment ago is not read back gap
//! by gap. A search and reading on from a page stay open without a limit.
pub mod delete;

use crate::evidence;
use psys_outlets::{
    BoxFuture,
    media::{Absent, describe, placeholder},
    receipt::{Saving, Savings},
    replay,
};
use psys_runtime::ChildHands;
use psys_session_journal::{
    Begun, Entries, Sessions, SummaryTrace,
    tools::{Effect, Gone, Identity, Pending, Reopened, Tools},
};
use psys_types::{
    ActResult, Block, Entry, FileRef, How, Item, Json, Message, Seen, SessionKey, SourceRef, Tool,
    output::{LOOK_BACK as NAME, WITHDRAWN, kept},
};
use serde::Deserialize;
use serde_json::json;
use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap, HashSet},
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
/// How many separate places of one shortened result a turn may read.
const PLACES: usize = 3;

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
            of a match to read that message or result, which attaches its files again. Text that \
            is still shown, also by an earlier call, needs no call."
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
    counted(tools, sessions, key, None)
}

/// The same with a report of every tool result that the model reads again.
#[must_use]
pub fn counted(
    tools: Arc<dyn Tools>,
    sessions: Sessions,
    key: SessionKey,
    savings: Option<Savings>,
) -> Arc<dyn Tools> {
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
        let result_read = (asked.seq).filter(|seq| {
            let of = |item: &Item| item.seq == *seq;
            let kind = entries
                .items
                .iter()
                .find(|item| of(item))
                .map(|item| &item.event);
            matches!(
                kind,
                Some(Entry::ToolResult { .. } | Entry::LateTool { .. })
            )
        });
        let result = answer(entries, &key, asked).unwrap_or_else(ActResult::Failed);
        if let (Some(savings), Some(_), ActResult::Quoted { text, .. }) =
            (&savings, result_read, &result)
        {
            savings(Saving::LookBack {
                bytes: text.len() as u64,
            });
        }
        attached(result, |file| sessions.holds(&key, file))
    })
}

/// Serve [`LOOK_BACK`] to each child as well, for its own journal alone.
#[must_use]
pub fn children(
    bind: Arc<ChildHands>,
    sessions: Sessions,
    savings: Option<Savings>,
) -> Arc<ChildHands> {
    Arc::new(move |key, grant| {
        let tools = bind(key, grant)?;
        let (sessions, savings) = (sessions.clone(), savings.clone());
        Ok(counted(tools, sessions, key.clone(), savings))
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

/// Name each file of a result. One whose original is gone stays out.
fn attached(mut result: ActResult, holds: impl Fn(&FileRef) -> bool) -> ActResult {
    if let ActResult::Quoted { text, files, .. } = &mut result {
        files.retain(|file| {
            let held = holds(file);
            text.push_str(&if held {
                format!("\n[file: {}]", describe(file))
            } else {
                format!("\n{}", placeholder(file, Absent::Missing))
            });
            held
        });
    }
    result
}

fn answer(entries: Entries, key: &SessionKey, asked: Arguments) -> Result<ActResult, String> {
    let offset = usize::try_from(asked.offset.unwrap_or(0)).unwrap_or(usize::MAX);
    match (asked.query.as_deref().map(str::trim), asked.seq) {
        (Some(query), None) if !query.is_empty() => {
            if query.len() > QUERY * 4 {
                return Err("The query is too long. Use a short phrase.".into());
            }
            let view = View::new(entries, key);
            Ok(view.record().search(query, offset))
        }
        (None | Some(""), Some(seq)) => {
            let limit = asked.limit.map(|n| usize::try_from(n).unwrap_or(MOST));
            let view = View::new(entries, key);
            view.record().read(seq, offset, limit)
        }
        _ => Err("Give either a query to search or the seq of one item to read.".into()),
    }
}

/// The record as one call sees it. Every text below borrows from it.
struct View<'a> {
    key: &'a SessionKey,
    trace: SummaryTrace,
    origins: Vec<(u64, SessionKey)>,
    cut: u64,
    /// Results before the cut that the request repeats all the same.
    whole: HashSet<u64>,
    /// How the last cut shortened each result.
    views: HashMap<u64, Range<usize>>,
}

/// One original as the model may read it.
struct Original<'a> {
    item: &'a Item,
    /// The tool that made it, if it is a result.
    tool: &'a str,
    text: Cow<'a, str>,
    /// Whether the next request no longer shows all of it.
    hidden: bool,
    /// What the next request leaves out of a result that no summary replaced.
    gaps: &'a [Range<usize>],
    /// The part that the next request shows, apart from the gaps.
    view: Range<usize>,
    files: &'a [FileRef],
}

/// A page that an earlier call returned.
struct Page {
    seq: u64,
    range: Range<usize>,
    /// Whether the next request still shows it.
    shown: bool,
    /// Whether the person has said nothing since.
    recent: bool,
}

impl<'a> View<'a> {
    fn new(mut entries: Entries, key: &'a SessionKey) -> Self {
        let last = entries
            .items
            .iter()
            .rev()
            .find_map(|item| match &item.event {
                Entry::Shortened(s) => Some((
                    s.cut,
                    s.views.iter().cloned().collect(),
                    replay::kept(&entries.items, s),
                )),
                _ => None,
            });
        let (cut, views, whole) = last.unwrap_or_default();
        Self {
            key,
            origins: std::mem::take(&mut entries.origins),
            trace: entries.summary_trace(),
            cut,
            whole,
            views,
        }
    }

    fn record(&self) -> Record<'_> {
        let mut calls = HashMap::new();
        let mut all = Vec::new();
        for (at, item) in self.trace.originals() {
            let Some((tool, text, files)) = content(item, &mut calls) else {
                continue;
            };
            let (gaps, view) = match &item.event {
                Entry::ToolResult { view, gaps, .. } | Entry::LateTool { view, gaps, .. }
                    if at > self.cut =>
                {
                    let view = self.views.get(&item.seq).unwrap_or(view);
                    (gaps.as_slice(), view.start..view.end.min(text.len()))
                }
                _ => (&[][..], 0..text.len()),
            };
            all.push(Original {
                item,
                tool,
                text,
                hidden: at <= self.cut || !self.whole(item),
                gaps,
                view,
                files,
            });
        }
        // An earlier result of this tool can hold a file as well.
        let shown = self
            .trace
            .originals()
            .filter(|(at, item)| *at > self.cut || self.whole.contains(&item.seq));
        let attached = shown
            .flat_map(|(_, item)| match &item.event {
                Entry::Words(Message { files, .. })
                | Entry::ToolResult { files, .. }
                | Entry::LateTool { files, .. } => files.as_slice(),
                _ => &[],
            })
            .map(|file| file.sha256.as_str())
            .collect();
        Record {
            view: self,
            all,
            pages: self.pages(),
            attached,
        }
    }

    /// Whether the view of a result leaves nothing out.
    fn whole(&self, item: &Item) -> bool {
        match &item.event {
            Entry::ToolResult {
                text, view, gaps, ..
            }
            | Entry::LateTool {
                text, view, gaps, ..
            } => kept(self.views.get(&item.seq).unwrap_or(view), gaps) >= text.len(),
            _ => true,
        }
    }

    /// The pages that this tool has returned. A withdrawn one is gone.
    fn pages(&self) -> Vec<Page> {
        let mut reads = HashSet::new();
        let mut pages: Vec<Page> = Vec::new();
        for (at, item) in self.trace.originals() {
            match &item.event {
                Entry::Words(_) => pages.iter_mut().for_each(|page| page.recent = false),
                Entry::Answer { answer, .. } => {
                    reads.extend(answer.blocks.iter().filter_map(|block| match block {
                        Block::Call { id, tool, args, .. } if tool == LOOK_BACK => {
                            let asked = serde_json::from_str::<Arguments>(&args.0).ok()?;
                            asked.seq.map(|_| id.as_str())
                        }
                        _ => None,
                    }));
                }
                Entry::ToolResult { id, text, .. } if reads.remove(id.as_str()) => {
                    let shown = at > self.cut && self.whole(item);
                    pages.extend(head(text).map(|(seq, range)| Page {
                        seq,
                        range,
                        shown,
                        recent: true,
                    }));
                }
                _ => {}
            }
        }
        pages
    }
}

/// Which item and which of its bytes a page holds, by its first line.
fn head(page: &str) -> Option<(u64, Range<usize>)> {
    let line = page.lines().next()?.strip_prefix("[seq ")?;
    let (seq, rest) = line.split_once(" | ")?;
    let (range, _) = rest.split_once("| bytes ")?.1.split_once(" of ")?;
    let (start, end) = range.split_once('-')?;
    Some((seq.parse().ok()?, start.parse().ok()?..end.parse().ok()?))
}

struct Record<'a> {
    view: &'a View<'a>,
    all: Vec<Original<'a>>,
    pages: Vec<Page>,
    /// Hashes of the files that no summary took out of the request.
    attached: HashSet<&'a str>,
}

impl Record<'_> {
    /// The lines whose withdrawal removes a copy of this item.
    fn sources(&self, item: &Original<'_>) -> Vec<SourceRef> {
        sources(self.view.key, item.item, &self.view.origins)
    }

    /// Why this page is not returned, if it is not.
    fn refusal(&self, item: &Original<'_>, range: &Range<usize>) -> Option<String> {
        let seq = item.item.seq;
        let pages = || self.pages.iter().filter(|page| page.seq == seq);
        let repeats = |page: &Page| {
            page.shown && page.range.start <= range.start && range.end <= page.range.end
        };
        // The first page is also how a file comes back.
        let files = range.start == 0 && !item.files.is_empty();
        if !files && pages().any(repeats) {
            return Some(format!(
                "Bytes {}-{} of item {seq} are already shown by an earlier {LOOK_BACK} result. \
                 Answer from it, or search with a query for what is missing.",
                range.start, range.end
            ));
        }
        let goes_on = |range: &Range<usize>| pages().any(|page| page.range.end == range.start);
        let places = pages().filter(|page| page.recent && !goes_on(&page.range));
        if !item.gaps.is_empty() && !goes_on(range) && places.count() >= PLACES {
            return Some(format!(
                "{PLACES} places of item {seq} were read since the last message, and its shortened \
                 result is still shown. Answer from these. If a detail is still missing, search \
                 with a query for it, or read on from the end of a page."
            ));
        }
        None
    }

    /// Without a `limit`, a page that starts in a gap ends with it, because what
    /// follows is still shown.
    fn read(&self, seq: u64, offset: usize, limit: Option<usize>) -> Result<ActResult, String> {
        // Say the same of private, withdrawn and missing items.
        let Some(item) = self.all.iter().find(|item| item.item.seq == seq) else {
            return Err(format!(
                "No message or result to read at seq {seq}. Search with a query to find one."
            ));
        };
        let size = item.text.len();
        if offset > size || (offset == size && size > 0) {
            return Err(format!("Item {seq} ends at byte {size}."));
        }
        let mut range = page(&item.text, offset, limit.unwrap_or(PAGE).clamp(1, MOST));
        let gap = item.gaps.iter().find(|gap| gap.contains(&range.start));
        let gap = gap
            .filter(|gap| limit.is_none() && gap.end <= range.end && item.view.contains(&gap.end));
        if let Some(gap) = gap {
            range.end = gap.end;
        }
        if let Some(refusal) = self.refusal(item, &range) {
            return Ok(ActResult::Completed(refusal));
        }
        let mut head = format!(
            "[seq {seq} | {} | bytes {}-{} of {size} | remaining: {}",
            item.label(),
            range.start,
            range.end,
            size - range.end
        );
        if gap.is_some() {
            head.push_str(" | what follows is still shown");
        } else if range.end < size {
            head.push_str(&format!(" | next_offset: {}", range.end));
        }
        let mut text = format!("{head}]\n{}", &item.text[range]);
        // The first page brings the files, and one that is still there stays.
        let mut files = Vec::new();
        for file in item.files.iter().filter(|_| offset == 0) {
            if self.attached.contains(file.sha256.as_str()) {
                text.push_str(&format!("\n[{} · still attached]", describe(file)));
            } else {
                files.push(file.clone());
            }
        }
        Ok(ActResult::Quoted {
            text,
            from: self.sources(item),
            files,
        })
    }

    fn search(&self, query: &str, skip: usize) -> ActResult {
        let hidden = || self.all.iter().rev().filter(|item| item.hidden);
        if hidden().next().is_none() {
            return ActResult::Completed(
                "Nothing in this conversation has been summarized or shortened yet.".into(),
            );
        }
        let phrase = Phrase::new(query);
        let words: Vec<_> = query.split_whitespace().map(Phrase::new).collect();
        let (mut found, any) = matches(hidden(), |text, from| phrase.find(text, from), skip);
        let loose = !any && words.len() > 1;
        if loose {
            // Show the place of the longest word, which says the most.
            let main = words.iter().max_by_key(|word| word.folded.len());
            let all =
                hidden().filter(|item| words.iter().all(|word| word.find(&item.text, 0).is_some()));
            (found, _) = matches(all, |text, from| main?.find(text, from), skip);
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
                item.item.seq,
                item.label(),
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
            from.extend(self.sources(item));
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
            files: vec![],
        }
    }
}

/// An item, one place in it, and whether it has places left out.
type Match<'a> = (&'a Original<'a>, Range<usize>, bool);

/// One match more than a page holds, newest item first, and whether there was
/// any at all before `skip`.
fn matches<'a>(
    items: impl Iterator<Item = &'a Original<'a>>,
    find: impl Fn(&str, usize) -> Option<Range<usize>>,
    skip: usize,
) -> (Vec<Match<'a>>, bool) {
    let mut any = false;
    let found = items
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
            any |= !places.is_empty();
            let others = places.len() > PER_ITEM;
            places.truncate(PER_ITEM);
            places.into_iter().map(move |at| (item, at, others))
        })
        .skip(skip)
        .take(MATCHES + 1)
        .collect();
    (found, any)
}

/// Text to compare without regard to case, at positions of the original.
struct Phrase {
    folded: Vec<char>,
    first: First,
}

/// Which bytes can begin a match. Most of a long log cannot, and is passed over
/// in blocks without decoding a character.
#[derive(Clone, Copy)]
enum First {
    /// An ASCII character and the two after it, in lowercase. `None` accepts
    /// anything, as does a byte of the text outside ASCII.
    Ascii(u8, [Option<u8>; 2]),
    /// A character of three bytes that no other one folds to, such as Hangul.
    Exact([u8; 3]),
    /// Any other character outside ASCII, which can have several forms.
    Cased,
}

/// The same for every form of a letter. Some have two lowercase ones, such as
/// the Greek sigma, that share an uppercase one.
fn fold(c: char) -> impl Iterator<Item = char> {
    c.to_uppercase().flat_map(char::to_lowercase)
}

/// Sets the bit that tells an uppercase ASCII letter from a lowercase one. It
/// makes a few other characters equal as well, so a full comparison follows.
const LOWER: u8 = 0x20;

/// Whether a character that starts with these bytes can fold to ASCII first,
/// such as the sharp s, the kelvin sign and the Latin ligatures. A test compares
/// every character, so a new Unicode version cannot add one unnoticed.
#[inline(always)]
fn folds_to_ascii(a: u8, b: u8) -> bool {
    (a == 0xc3) & (b == 0x9f)
        | (a == 0xc4) & ((b == 0xb0) | (b == 0xb1))
        | (a == 0xc5) & (b == 0xbf)
        | (a == 0xc7) & (b == 0xb0)
        | (a == 0xe1) & (b == 0xba)
        | (a == 0xe2) & (b == 0x84)
        | (a == 0xef) & (b == 0xac)
        | (a == 0xf0) & (b == 0x9d)
}

/// Scripts of three bytes without case: most of Asia's, and Hangul.
fn caseless(c: char) -> bool {
    matches!(c, '\u{3000}'..='\u{9fff}' | '\u{ac00}'..='\u{d7a3}')
}

impl First {
    fn new(folded: &[char]) -> Self {
        let Some(&first) = folded.first() else {
            return Self::Cased;
        };
        let ascii = |c: char| u8::try_from(c).ok().filter(u8::is_ascii);
        if let Some(first) = ascii(first) {
            // Nothing is known after a character that only another form matches.
            let one = folded.get(1).copied().and_then(ascii);
            let two = one.and_then(|_| folded.get(2).copied().and_then(ascii));
            Self::Ascii(first | LOWER, [one, two].map(|c| c.map(|c| c | LOWER)))
        } else if caseless(first) {
            let mut bytes = [0; 3];
            first.encode_utf8(&mut bytes);
            Self::Exact(bytes)
        } else {
            Self::Cased
        }
    }

    /// The first place at or after `from` where a match can begin. It is
    /// always the first byte of a character.
    #[inline]
    fn next(self, bytes: &[u8], from: usize) -> Option<usize> {
        match self {
            Self::Ascii(first, [one, two]) => {
                let follows = |byte: u8, wanted: Option<u8>| {
                    wanted.is_none() | (byte >= 0x80) | (byte | LOWER == wanted.unwrap_or(0))
                };
                scan(
                    bytes,
                    from,
                    #[inline(always)]
                    |[a, b, c]| {
                        (a | LOWER == first) & follows(b, one) & ((b >= 0x80) | follows(c, two))
                    },
                    #[inline(always)]
                    |[a, b, _]| folds_to_ascii(a, b),
                )
            }
            Self::Exact(bytes_of) => scan(bytes, from, |_| false, |found| found == bytes_of),
            Self::Cased => scan(bytes, from, |_| false, |[a, _, _]| a >= 0xc0),
        }
    }
}

/// The first place whose three bytes pass `plain`, or `wide` where a block has
/// any byte outside ASCII. A fixed block without early exits lets the compiler
/// compare many bytes at once.
#[inline(always)]
fn scan(
    bytes: &[u8],
    from: usize,
    plain: impl Fn([u8; 3]) -> bool,
    wide: impl Fn([u8; 3]) -> bool,
) -> Option<usize> {
    const BLOCK: usize = 64;
    let mut at = from;
    while let Some(block) = bytes
        .get(at..)
        .and_then(<[u8]>::first_chunk::<{ BLOCK + 2 }>)
    {
        let mut found = false;
        let mut high = 0;
        for i in 0..BLOCK {
            found |= plain([block[i], block[i + 1], block[i + 2]]);
            high |= block[i];
        }
        if high >= 0x80 {
            for i in 0..BLOCK {
                found |= wide([block[i], block[i + 1], block[i + 2]]);
            }
        }
        if found {
            break;
        }
        at += BLOCK;
    }
    // Past the end nothing follows, and a full comparison finds that out.
    let byte = |i: usize| bytes.get(i).copied().unwrap_or(0x80);
    (at..bytes.len()).find(|&i| {
        let three = [byte(i), byte(i + 1), byte(i + 2)];
        plain(three) || wide(three)
    })
}

impl Phrase {
    fn new(text: &str) -> Self {
        let folded: Vec<_> = text.chars().flat_map(fold).collect();
        Self {
            first: First::new(&folded),
            folded,
        }
    }

    /// The first match that starts at or after `from`, a character boundary.
    fn find(&self, text: &str, from: usize) -> Option<Range<usize>> {
        let mut next = from;
        while let Some(start) = self.first.next(text.as_bytes(), next) {
            if let Some(end) = self.end(text, start) {
                return Some(start..end);
            }
            next = start + 1;
        }
        None
    }

    /// Where a match that begins at `start` ends.
    fn end(&self, text: &str, start: usize) -> Option<usize> {
        let mut wanted = self.folded.iter().copied().peekable();
        wanted.peek()?;
        for (at, c) in text[start..].char_indices() {
            for lower in fold(c) {
                // The phrase may end inside a character with several.
                if wanted.peek().is_some_and(|next| *next != lower) {
                    return None;
                }
                wanted.next();
            }
            if wanted.peek().is_none() {
                return Some(start + at + c.len_utf8());
            }
        }
        None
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

impl Original<'_> {
    /// What to call it.
    fn label(&self) -> String {
        match &self.item.event {
            Entry::Words(_) => "user message".into(),
            Entry::Note(..) => "note".into(),
            Entry::Answer { .. } => "your message".into(),
            Entry::ToolResult { how, .. } | Entry::LateTool { how, .. } => {
                format!("{} result{}", self.tool, outcome(*how))
            }
            _ => format!("{} result", self.tool),
        }
    }
}

/// The tool of a result and the text of an item. `calls` names the tool of each
/// open call. Leave out this tool's own calls and results, which only repeat
/// other items.
fn content<'a>(
    item: &'a Item,
    calls: &mut HashMap<&'a str, &'a str>,
) -> Option<(&'a str, Cow<'a, str>, &'a [FileRef])> {
    let mut tool = "";
    let mut files: &[FileRef] = &[];
    let text = match &item.event {
        Entry::Words(words) => {
            files = &words.files;
            Cow::Borrowed(words.text.as_str())
        }
        // The trace holds no other note. Check again where it leaves the record.
        Entry::Note(_, note) if note.seen == Seen::Everyone => note.text.as_str().into(),
        Entry::Answer { answer, .. } => {
            let mut parts: Vec<Cow<'_, str>> = Vec::new();
            for block in &answer.blocks {
                match block {
                    Block::Text(text) if !text.is_empty() => parts.push(text.as_str().into()),
                    Block::Call { id, tool, args, .. } => {
                        calls.insert(id, tool);
                        if tool != LOOK_BACK && tool != delete::DELETE_MESSAGES {
                            parts.push(format!("[called {tool} {}]", args.0).into());
                        }
                    }
                    _ => {}
                }
            }
            match parts.len() {
                0 | 1 => parts.pop().unwrap_or_default(),
                _ => parts.join("\n").into(),
            }
        }
        Entry::ToolResult {
            id,
            text,
            from,
            files: returned,
            ..
        }
        | Entry::LateTool {
            id,
            text,
            from,
            files: returned,
            ..
        } => {
            files = returned;
            tool = calls.remove(id.as_str()).unwrap_or("tool");
            if matches!(tool, LOOK_BACK | delete::DELETE_MESSAGES) || !from.is_empty() {
                return None;
            }
            text.as_str().into()
        }
        Entry::ChildSettled(child) => {
            tool = calls.remove(child.call_id.as_str()).unwrap_or("tool");
            child.result.as_str().into()
        }
        _ => return None,
    };
    // A person can send a file without a word.
    ((!text.is_empty() || !files.is_empty()) && text != WITHDRAWN).then_some((tool, text, files))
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
mod properties;
#[cfg(test)]
mod tests;
