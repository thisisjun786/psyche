// SPDX-License-Identifier: AGPL-3.0-only
//! The list of what a longer request still needs, written by the model.
//!
//! Only an explicit list counts. Nothing is read out of the conversation's
//! wording, so a greeting or a single step never has open work. The journal
//! holds each list as an ordinary call, which also carries it over a restart.
use crate::evidence;
use psys_runtime::advice::{Context, Unfinished};
use psys_session_journal::{Entries, Sessions, tools::Tools};
use psys_types::{
    ActResult, Block, Entry, How, Item, Json, RunId, SessionKey, SourceRef, Stop, Tool,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// The tool that replaces the list. It changes nothing but the conversation.
pub const LIST: &str = "work_list";
const MOST: usize = 30;
/// Token room beside a summary. The runtime bounds the characters as well.
const ROOM: u64 = 8_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    items: Vec<Part>,
}

/// One item of the list, as the model wrote it. A screen shows the same words
/// that stay beside a summary for the model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Part {
    pub text: String,
    pub done: bool,
    /// What shows its state. Empty if the model gave nothing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub evidence: String,
}

fn parse(args: &str) -> Result<Vec<Part>, String> {
    let Arguments { items } =
        serde_json::from_str(args).map_err(|error| format!("invalid {LIST} arguments: {error}"))?;
    if items.len() > MOST {
        return Err(format!("list at most {MOST} items"));
    }
    if items.iter().any(|item| item.text.trim().is_empty()) {
        return Err("every item needs a text".into());
    }
    Ok(items)
}

/// The whole list in a call to this tool, with its evidence. `None` for any
/// other tool and for a list that is refused.
#[must_use]
pub fn proposed(tool: &str, args: &str) -> Option<Vec<Part>> {
    (tool == LIST).then(|| parse(args).ok()).flatten()
}

/// The list that stands in a session, for a screen that opens later. Its open
/// items are those of [`WorkList::outstanding`]. Empty once a message the model
/// had read before it is withdrawn, since an item may quote that message.
#[must_use]
pub fn standing(entries: &Entries, key: &SessionKey) -> Vec<Part> {
    let Some((at, list)) = newest(&entries.items) else {
        return vec![];
    };
    let from = read_before(entries, key, at);
    let fallen = entries.items[at..]
        .iter()
        .any(|item| matches!(&item.event, Entry::Withdrawn { source } if from.contains(source)));
    if fallen { vec![] } else { list }
}

/// The place and text of the first open item in a call that replaces the list,
/// such as `2/4 Check the page`. `None` if nothing is open.
pub(crate) fn current(args: &str) -> Option<String> {
    let items = parse(args).ok()?;
    let at = items.iter().position(|item| !item.done)?;
    Some(format!("{}/{} {}", at + 1, items.len(), items[at].text))
}

#[must_use]
pub fn tool() -> Tool {
    Tool {
        name: LIST.into(),
        about: "Track the parts of a request that takes several separate steps, while you do them. \
            Skip it for a question, a single step or a plan you only propose. Each call replaces the \
            whole list. Update it when a part is checked and before your final answer. Leave out \
            what the person dropped. While parts are open, a final answer may be sent back to you."
            .into(),
        schema: Json(
            json!({"type":"object","additionalProperties":false,"required":["items"],
                "properties":{"items":{"type":"array","maxItems":MOST,"items":{
                    "type":"object","additionalProperties":false,"required":["text","done"],
                    "properties":{
                        "text":{"type":"string","minLength":1,"description":"One result the request needs."},
                        "done":{"type":"boolean"},
                        "evidence":{"type":"string","description":"What shows its state, such as a check you ran."}
                    }}}}})
            .to_string(),
        ),
    }
}

/// The current list of one conversation.
pub struct WorkList {
    sessions: Sessions,
    key: SessionKey,
    /// Without a call there is no list, and the journal need not be read.
    used: AtomicBool,
}

impl WorkList {
    /// `items` is what the session already holds.
    #[must_use]
    pub fn new(sessions: Sessions, key: SessionKey, items: &[Item]) -> Arc<Self> {
        let used = items.iter().any(|item| lists(item).next().is_some());
        Arc::new(Self {
            sessions,
            key,
            used: used.into(),
        })
    }

    /// Serve [`LIST`] beside the session's other tools.
    #[must_use]
    pub fn wrap(self: &Arc<Self>, tools: Arc<dyn Tools>) -> Arc<dyn Tools> {
        let list = self.clone();
        crate::actions::answered(tools, LIST, move |call| match parse(&call.args) {
            Ok(items) => {
                list.used.store(true, Ordering::Release);
                let done = items.iter().filter(|item| item.done).count();
                ActResult::Completed(format!("{done} done, {} open", items.len() - done))
            }
            Err(cause) => ActResult::Failed(cause),
        })
    }

    /// For [`psys_runtime::Parts::unfinished`]. An unreadable journal lists
    /// nothing, since a reminder is never worth ending a conversation.
    #[must_use]
    pub fn outstanding(&self, cx: Context<'_>) -> (u64, Vec<Unfinished>) {
        if cx.session != &self.key || !self.used.load(Ordering::Acquire) {
            return (0, vec![]);
        }
        let entries = self.sessions.current(&self.key);
        let work = entries.map(|entries| open(&entries, &self.key, cx.run));
        (ROOM, work.unwrap_or_default())
    }
}

/// The calls of an answer that carry a list, as call ID and arguments.
fn lists(item: &Item) -> impl DoubleEndedIterator<Item = (&str, &str)> {
    let blocks = match &item.event {
        Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => &answer.blocks[..],
        _ => &[],
    };
    blocks.iter().filter_map(|block| match block {
        Block::Call { id, tool, args, .. } if tool == LIST => Some((&**id, &*args.0)),
        _ => None,
    })
}

/// The newest accepted list and the place of its answer.
fn newest(items: &[Item]) -> Option<(usize, Vec<Part>)> {
    // A provider may use an ID again, so take the first result after the call.
    let accepted = |at: usize, call: &str| {
        let run = items[at].run;
        items[at..].iter().find_map(|item| match &item.event {
            Entry::ToolResult { id, how, .. } if item.run == run && id == call => Some(*how),
            _ => None,
        }) == Some(How::Done)
    };
    items.iter().enumerate().rev().find_map(|(at, item)| {
        let mut calls = lists(item).rev();
        let (_, args) = calls.find(|(id, _)| accepted(at, id))?;
        Some((at, parse(args).ok()?))
    })
}

/// The model may have worded an item after anything it had read, so it falls
/// with any of those messages. What was withdrawn before, it never read.
fn read_before(entries: &Entries, key: &SessionKey, at: usize) -> Vec<SourceRef> {
    let items = &entries.items;
    let gone: Vec<_> = items[..at]
        .iter()
        .filter_map(|item| match &item.event {
            Entry::Withdrawn { source } => Some(source),
            _ => None,
        })
        .collect();
    items[..at]
        .iter()
        .filter(|item| matches!(item.event, Entry::Words(_)))
        .map(|item| evidence::source(key, item, &entries.origins))
        .filter(|source| !gone.contains(&source))
        .collect()
}

/// What the newest accepted list leaves open. It holds an answer only if it was
/// written after the person last spoke. A list from before that may no longer
/// be what they want, so it only stays beside a summary.
fn open(entries: &Entries, key: &SessionKey, run: RunId) -> Vec<Unfinished> {
    let items = &entries.items;
    let Some((at, list)) = newest(items) else {
        return vec![];
    };
    let current = items[at].run == run
        && !items[at..]
            .iter()
            .any(|item| matches!(item.event, Entry::Placed(_)));
    let from = read_before(entries, key, at);
    list.into_iter()
        .filter(|item| !item.done)
        .map(|item| Unfinished {
            obligation: item.text,
            evidence: item.evidence,
            from: from.clone(),
            hold: current,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::key;
    use psys_types::{Answer, At, Delivery, Message, MessageId};

    fn said(id: u64) -> [Entry; 2] {
        [
            Entry::Words(Message {
                id: MessageId(id),
                text: "go".into(),
                delivery: Delivery::Immediate,
                files: vec![],
                speaker: None,
            }),
            Entry::Placed(MessageId(id)),
        ]
    }

    fn listed(args: &str, how: How) -> [Entry; 2] {
        [
            Entry::Answer {
                request: 1,
                attempt: 1,
                answer: Answer {
                    blocks: vec![Block::Call {
                        item_id: None,
                        id: "same".into(),
                        tool: LIST.into(),
                        args: Json(args.into()),
                    }],
                    end: Some(Stop::Calls),
                    native_stop: None,
                },
            },
            Entry::ToolResult {
                id: "same".into(),
                text: String::new(),
                how,
                view: 0..0,
                from: vec![],
                gaps: Vec::new(),
                repeats: Vec::new(),
                files: Vec::new(),
            },
        ]
    }

    fn entries(runs: Vec<Vec<Entry>>) -> Entries {
        let mut items = Vec::new();
        for (run, events) in runs.into_iter().enumerate() {
            for event in events {
                items.push(Item {
                    seq: items.len() as u64 + 1,
                    revision: 1,
                    at: At(1),
                    run: RunId(run as u64 + 1),
                    event,
                });
            }
        }
        Entries {
            utc_offsets: vec![None; items.len()],
            items,
            origins: vec![],
            withdrawn: Default::default(),
            launches: vec![],
        }
    }

    const TWO: &str =
        r#"{"items":[{"text":"one","done":true},{"text":"two","done":false,"evidence":"red"}]}"#;

    fn texts(work: &[Unfinished]) -> Vec<(&str, bool)> {
        let texts = work.iter().map(|w| (w.obligation.as_str(), w.hold));
        texts.collect()
    }

    #[test]
    fn only_the_newest_accepted_list_counts_and_new_words_release_the_answer() {
        let key = key("work");
        let read = |runs, run| open(&entries(runs), &key, RunId(run));
        assert!(read(vec![said(1).into()], 1).is_empty());

        let first = [said(1), listed(TWO, How::Done)].concat();
        let work = read(vec![first.clone()], 1);
        assert_eq!(texts(&work), [("two", true)]);
        assert_eq!((work[0].evidence.as_str(), work[0].from.len()), ("red", 1));

        // A refused list leaves the one before it in place.
        let bad = [first.clone(), listed("{}", How::Failed).into()].concat();
        assert_eq!(texts(&read(vec![bad], 1)), [("two", true)]);
        for empty in [
            r#"{"items":[]}"#,
            r#"{"items":[{"text":"two","done":true}]}"#,
        ] {
            let settled = [first.clone(), listed(empty, How::Done).into()].concat();
            assert!(read(vec![settled], 1).is_empty());
        }

        // Words in the same run, and any later run.
        let steered = [first.clone(), said(2).into()].concat();
        assert_eq!(texts(&read(vec![steered], 1)), [("two", false)]);
        let next = read(vec![first, said(2).into()], 2);
        assert_eq!(texts(&next), [("two", false)]);
    }

    #[test]
    fn an_item_falls_with_every_message_read_before_it() {
        let key = key("work");
        let source = |seq| {
            let entries = entries(vec![said(1).into(), said(2).into()]);
            evidence::source(&key, &entries.items[seq], &[])
        };
        let withdrawn = Entry::Withdrawn { source: source(0) };
        let list = listed(TWO, How::Done);
        let all = [said(1), said(2), list.clone()].concat();
        let work = open(&entries(vec![all]), &key, RunId(1));
        assert_eq!(work[0].from, [source(0), source(2)]);
        // A screen shows both items until a message behind them is withdrawn.
        let mut kept = [said(1), said(2), list.clone()].concat();
        let shown = standing(&entries(vec![kept.clone()]), &key);
        assert_eq!(Some(shown), proposed(LIST, TWO));
        kept.push(withdrawn.clone());
        assert_eq!(standing(&entries(vec![kept]), &key), []);
        // A list written after the withdrawal does not depend on it.
        let after = [
            said(1).to_vec(),
            said(2).to_vec(),
            vec![withdrawn],
            list.into(),
        ]
        .concat();
        let work = open(&entries(vec![after]), &key, RunId(1));
        assert_eq!(work[0].from, [source(2)]);
    }

    #[test]
    fn a_list_needs_texts_and_a_sensible_length() {
        assert!(parse(TWO).is_ok());
        assert!(parse(r#"{"items":[{"text":" ","done":false}]}"#).is_err());
        assert!(parse(r#"{"items":[{"text":"one"}]}"#).is_err());
        let many = vec![json!({"text":"one","done":false}); MOST + 1];
        assert!(parse(&json!({ "items": many }).to_string()).is_err());
        let tool = tool();
        assert!(serde_json::from_str::<serde_json::Value>(&tool.schema.0).is_ok());
        assert_eq!(crate::hands::classify(&tool.name), psys_types::Kind::Read);
        assert!(!crate::hands::worker_tool(&tool.name));
    }
}
