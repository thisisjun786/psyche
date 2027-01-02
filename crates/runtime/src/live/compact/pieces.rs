// SPDX-License-Identifier: AGPL-3.0-only
//! Summarize a front that the summary model cannot read at once.
//!
//! The front is read from its start, as much as fits at a time, and each answer
//! goes in front of the next part. A tool call stays with its results. An
//! exchange that does not fit even alone is read as text in several parts, so
//! nothing of it is skipped. The cut itself happens once, after the last part.
use super::*;
use std::collections::VecDeque;

type Group = Vec<ConversationItem>;

/// With less room for the next part than this, no summary can get on.
const LEAST: u64 = 256;
/// Tokens of a part that are not its text: the speaker and the framing.
const FRAME: u64 = 40;

pub(in crate::live) struct Pieces {
    pub format: Format,
    /// Settings and tools, without any message.
    base: Request,
    instruction: ConversationItem,
    /// The summary of every part before `asked`.
    previous: Option<String>,
    asked: Vec<Group>,
    rest: VecDeque<Group>,
    /// Estimated tokens for the previous summary and the next part together.
    room: u64,
}

fn says(text: String) -> ConversationItem {
    ConversationItem {
        role: Role::User,
        blocks: vec![Block::Text(text)],
    }
}

fn weight(group: &[ConversationItem]) -> u64 {
    group.iter().map(cost::message).sum()
}

/// Each message alone, or a call together with everything up to its results.
fn groups(messages: Vec<ConversationItem>) -> VecDeque<Group> {
    let mut groups = VecDeque::<Group>::new();
    let mut open = BTreeSet::new();
    for message in messages {
        let goes_on = !open.is_empty();
        for block in &message.blocks {
            match block {
                Block::Call { id, .. } => {
                    open.insert(id.clone());
                }
                Block::Result { id, .. } => {
                    open.remove(id);
                }
                _ => {}
            }
        }
        match groups.back_mut().filter(|_| goes_on) {
            Some(group) => group.push(message),
            None => groups.push_back(vec![message]),
        }
    }
    groups
}

/// One exchange as text in parts of at most `room` tokens.
fn split(group: Group, room: u64) -> impl DoubleEndedIterator<Item = Group> {
    let most = usize::try_from(room.saturating_sub(FRAME) * 4).unwrap_or(usize::MAX);
    let mut parts = Vec::new();
    for message in group {
        let speaker = match message.role {
            Role::User => "User",
            Role::Assistant => "Assistant",
        };
        for block in message.blocks {
            let (label, text) = match block {
                Block::Text(text) => (speaker.to_owned(), text),
                Block::Call { tool, args, .. } => (format!("Call of {tool}"), args.0),
                Block::Result { text, .. } => ("Result".to_owned(), text),
                Block::Media { .. } => {
                    let alone = ConversationItem {
                        role: Role::User,
                        blocks: vec![block],
                    };
                    parts.push(if cost::message(&alone) <= room {
                        alone
                    } else {
                        says(format!("{speaker}: [A file too large to read here]"))
                    });
                    continue;
                }
                // Only the provider that made it can read it.
                Block::Opaque { .. } => continue,
            };
            let mut left = text.as_str();
            while !left.is_empty() {
                let (part, more) = left.split_at(left.floor_char_boundary(most));
                parts.push(says(format!("{label}: {part}")));
                left = more;
            }
        }
    }
    parts.into_iter().map(|part| vec![part])
}

impl Pieces {
    fn before(&self) -> u64 {
        let text = self.previous.clone();
        text.map_or(0, |text| cost::message(&says(text)))
    }

    /// The request for the next part. `None` once all is read, or if the summary
    /// so far leaves no room for more.
    pub fn ask(&mut self) -> Option<Request> {
        let mut left = self.room.saturating_sub(self.before());
        if left < LEAST {
            return None;
        }
        while let Some(group) = self.rest.pop_front() {
            let size = weight(&group);
            if size <= left {
                left -= size;
                self.asked.push(group);
            } else if self.asked.is_empty() || size > self.room && left >= LEAST {
                // No part has room for all of it, so it may begin in this one.
                for part in split(group, left).rev() {
                    self.rest.push_front(part);
                }
            } else {
                self.rest.push_front(group);
                break;
            }
        }
        if self.asked.is_empty() {
            return None;
        }
        let mut request = self.base.clone();
        request.messages.extend(self.previous.clone().map(says));
        request
            .messages
            .extend(self.asked.iter().flatten().cloned());
        request.messages.push(self.instruction.clone());
        Some(request)
    }

    /// The summary of everything up to here.
    pub fn read(&mut self, summary: String) {
        self.asked.clear();
        self.previous = Some(summary);
    }

    /// The provider counts more tokens than the estimate. Ask for half as much.
    pub fn refused(&mut self) {
        let asked: u64 = self.asked.iter().map(|group| weight(group)).sum();
        self.room = self.before() + asked / 2;
        for group in std::mem::take(&mut self.asked).into_iter().rev() {
            self.rest.push_front(group);
        }
    }

    /// The summary so far and the messages that it has not read.
    pub fn end(self) -> (Option<String>, Vec<ConversationItem>) {
        let unread = self.asked.into_iter().chain(self.rest).flatten();
        (self.previous, unread.collect())
    }
}

/// The messages that a cut replaces, with every withdrawal since.
pub(super) fn front(
    key: &psys_types::SessionKey,
    items: Vec<Item>,
    cut: u64,
) -> Result<Vec<ConversationItem>, Error> {
    let prefix: Vec<_> = items
        .into_iter()
        .filter_map(|mut i| {
            if let Entry::Shortened(s) = &mut i.event {
                // Earlier views of the surviving tail are not part
                // of this temporary projection of the prefix.
                s.views.retain(|(seq, _)| *seq <= cut);
            } else if i.seq > cut
                && !matches!(
                    i.event,
                    Entry::Withdrawn { .. } | Entry::ModelChanged { .. }
                )
            {
                return None;
            }
            Some(i)
        })
        .collect();
    let (_, request, _) =
        replay(key, &prefix).map_err(|_| Error::Invalid("invalid recovery prefix"))?;
    Ok(request.messages)
}

impl Driver {
    /// Whether the summary model is known to be too small for this whole prompt.
    pub(in crate::live) fn too_small(&self, request: &Request, used: u64) -> bool {
        let Some(route) = self.app.parts.summary_for(self.session.key()) else {
            return false;
        };
        let output = route.profile.max_output.unwrap_or(request.max_output);
        let least = used.saturating_add(u64::from(output).min(ANSWER));
        let window = self.app.parts.context_window.or(route.window);
        window.is_some_and(|window| window > 0 && least > window)
    }

    /// The front of a planned cut in parts. `refused` if the whole was too long.
    pub(super) fn pieces(&self, summary: &Summary, refused: bool) -> Result<Option<Pieces>, Error> {
        let key = self.session.key();
        let mut items = self.session.items()?.to_vec();
        history::Withdrawals::project(&self.session, &mut items);
        let (format, mut base, _) = replay(key, &items)
            .map_err(|e| Error::Failure(format!("cannot replay the request: {e:?}")))?;
        // What was refused had everything after the cut too.
        let whole = estimate(&base);
        base.messages.clear();
        base.shape = None;
        let (mut messages, instruction) = match summary {
            Summary::Automatic(reduction) => {
                let asked = reduction.request(&base).and_then(|mut r| r.messages.pop());
                (front(key, items, reduction.cut())?, asked)
            }
            Summary::Overflow(recovery, _) => {
                let mut messages = recovery
                    .request()
                    .map_or_else(Vec::new, |r| r.messages.clone());
                let asked = messages.pop();
                (messages, asked)
            }
            Summary::Folded(..) => return Ok(None),
        };
        let Some(instruction) = instruction else {
            return Ok(None);
        };
        let reads = self.app.model(key).reads(&base.model);
        psys_outlets::media::admit(&mut messages, reads);
        let route = self.app.parts.summary_for(key);
        let window = self
            .app
            .parts
            .context_window
            .or_else(|| route.as_ref().and_then(|r| r.window))
            .or_else(|| self.app.window(key, &base.model))
            .filter(|window| *window > 0);
        if let Some(limit) = route.and_then(|r| r.profile.max_output) {
            base.max_output = limit;
        }
        let fixed = estimate(&base) + cost::message(&instruction);
        let known = window.map_or(u64::MAX, |window| {
            window
                .saturating_sub(budget(window, &base).reserve)
                .saturating_sub(fixed)
        });
        Ok(Some(Pieces {
            format,
            base,
            instruction,
            previous: None,
            asked: Vec::new(),
            rest: groups(messages),
            room: if refused { known.min(whole / 2) } else { known },
        }))
    }

    /// Send the next part. The cut of `summary` waits for the last one.
    pub(super) fn launch_piece(
        &mut self,
        summary: Summary,
        pieces: Pieces,
        request: Request,
    ) -> Result<(), Error> {
        let format = pieces.format;
        self.summary = Some(Summary::Folded(Box::new(summary), Box::new(pieces)));
        self.launch_model(format, request, Some(Reset::Shortened), None)
    }

    /// Start with the first part if the summary model cannot read the whole.
    /// Otherwise the summary comes back.
    pub(in crate::live) fn fold_first(
        &mut self,
        summary: Summary,
        request: &Request,
        used: u64,
    ) -> Result<Option<Summary>, Error> {
        if self.too_small(request, used)
            && let Some(mut pieces) = self.pieces(&summary, false)?
            && let Some(first) = pieces.ask()
        {
            self.launch_piece(summary, pieces, first)?;
            return Ok(None);
        }
        Ok(Some(summary))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_types::{Affinity, Instructions, Json, Lane};

    fn pieces(messages: Vec<ConversationItem>, room: u64) -> Pieces {
        Pieces {
            format: Format::Messages,
            base: Request {
                model: "fixture".into(),
                thinking: None,
                effort: String::new(),
                max_output: 64,
                lane: Lane("chat".into()),
                affinity: Affinity::Lane(Lane("chat".into())),
                tools: vec![],
                instructions: Instructions::default(),
                messages: vec![],
                shape: None,
            },
            instruction: says("Summarize.".into()),
            previous: None,
            asked: vec![],
            rest: groups(messages),
            room,
        }
    }

    fn text(messages: &[ConversationItem]) -> String {
        let blocks = messages.iter().flat_map(|m| &m.blocks);
        let text = blocks.filter_map(|block| match block {
            Block::Text(text) | Block::Result { text, .. } => Some(text.as_str()),
            Block::Call { args, .. } => Some(args.0.as_str()),
            _ => None,
        });
        text.collect::<Vec<_>>().join("\n")
    }

    /// Read everything and return what each request carried besides the instruction.
    fn all(mut pieces: Pieces) -> Vec<Vec<ConversationItem>> {
        let mut asked = vec![];
        while let Some(mut request) = pieces.ask() {
            assert_eq!(request.messages.pop(), Some(says("Summarize.".into())));
            assert!(weight(&request.messages) <= pieces.room);
            asked.push(request.messages);
            pieces.read(format!("summary {}", asked.len()));
        }
        let (previous, unread) = pieces.end();
        assert_eq!(previous, Some(format!("summary {}", asked.len())));
        assert!(unread.is_empty());
        asked
    }

    #[test]
    fn a_call_stays_with_its_results_and_each_part_builds_on_the_last() {
        let call = |id: &str| Block::Call {
            id: id.into(),
            item_id: None,
            tool: "read".into(),
            args: Json("{}".into()),
        };
        let result = |id: &str| ConversationItem {
            role: Role::User,
            blocks: vec![Block::Result {
                id: id.into(),
                text: "r".repeat(600),
                error: false,
            }],
        };
        let asks = ConversationItem {
            role: Role::Assistant,
            blocks: vec![call("a"), call("b")],
        };
        let messages = vec![says("w".repeat(600)), asks, result("a"), result("b")];
        let asked = all(pieces(messages.clone(), 400));
        assert_eq!(asked.len(), 2);
        assert_eq!(asked[0], messages[..1]);
        assert_eq!(asked[1][0], says("summary 1".into()));
        assert_eq!(asked[1][1..], messages[1..]);
    }

    #[test]
    fn an_exchange_larger_than_the_window_is_read_to_its_end() {
        let words = (0..2000).map(|n| format!("한{n}")).collect::<Vec<_>>();
        let asked = all(pieces(vec![says(words.join(" "))], 400));
        assert!(asked.len() > 5);
        let read = asked
            .iter()
            .flatten()
            .map(|m| text(std::slice::from_ref(m)));
        let read = read.filter_map(|t| t.strip_prefix("User: ").map(str::to_owned));
        assert_eq!(read.collect::<String>(), words.join(" "));
    }

    #[test]
    fn a_refused_part_is_halved_and_nothing_of_it_is_lost() {
        let messages: Vec<_> = (0..8).map(|n| says(format!("{n}").repeat(400))).collect();
        let mut pieces = pieces(messages.clone(), 10_000);
        assert_eq!(pieces.ask().unwrap().messages.len(), 9);
        pieces.refused();
        assert_eq!(pieces.ask().unwrap().messages[..4], messages[..4]);
        pieces.read("so far".into());
        // A provider that refuses everything ends it, with what is known kept.
        while pieces.ask().is_some() {
            pieces.refused();
        }
        let (previous, unread) = pieces.end();
        assert_eq!(previous.as_deref(), Some("so far"));
        let unread = text(&unread).replace("User: ", "").replace('\n', "");
        assert_eq!(unread, text(&messages[4..]).replace('\n', ""));
    }
}
