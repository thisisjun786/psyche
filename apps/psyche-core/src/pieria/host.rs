// SPDX-License-Identifier: AGPL-3.0-only
//! What Psyche Core lends the behavior engine: its clock, one conversation of
//! its journal, the person's exclusions and its judge. Every rule about
//! corrections, contacts and open decisions lives in `psys_behavior`.
use crate::live::Wall;
use psys_behavior::host::{Conversation, Host, Judges, Moment, Said, Switched};
use psys_kit::{
    exclusions::Exclusions,
    judgments::{CONFIDENCE, Judge, Last},
};
use psys_model::Clock;
use psys_outlets::{
    BoxFuture,
    judgment::{JudgmentOutlet, JudgmentScope},
};
use psys_session_journal::Sessions;
use psys_types::{At, Block, Entry, Item, Note, SessionKey, SourceRef, Stop};

/// How much of the conversation the judge reads.
const LINES: usize = 12;
const CHARS: usize = 400;

/// The clock and the person's exclusions.
pub(crate) struct Desk(pub Exclusions);

impl Host for Desk {
    fn now(&self) -> At {
        Wall.now()
    }

    fn utc_offset_min(&self, at: At) -> Option<i32> {
        psys_session_journal::utc_offset_min(at)
    }

    fn sleep(&self, ms: u64) -> BoxFuture<'_, ()> {
        Box::pin(Wall.sleep(ms))
    }

    fn permitted(&self, text: &str) -> Option<String> {
        self.0.receipt(text.into())
    }

    fn report(&self, line: &str) {
        eprintln!("psyche: {line}");
    }
}

/// The open conversation in the journal.
pub(crate) struct Talk {
    pub db: Sessions,
    pub key: SessionKey,
    pub exclusions: Exclusions,
}

/// The agent's last answer and the person's words before it.
pub(crate) struct Exchange {
    pub answer: String,
    pub at: At,
    pub asked: String,
    /// The answer first.
    pub sources: Vec<SourceRef>,
}

fn unreadable(cause: impl std::fmt::Debug) -> String {
    format!("cannot read this conversation: {cause:?}")
}

fn words(item: &&Item) -> bool {
    matches!(item.event, Entry::Words(_))
}

impl Talk {
    /// The last answer, if its turn ended with it. Withdrawn lines are left
    /// out, and so is an answer without words.
    pub fn exchange(&self) -> Result<Option<Exchange>, String> {
        Ok(self.given(None)?.pop().map(|(_, said)| said))
    }

    /// Every answer after this line whose turn ended with it, the oldest first.
    pub fn exchanges(&self, after: u64) -> Result<Vec<(u64, Exchange)>, String> {
        self.given(Some(after))
    }

    /// The last line there is.
    pub fn end(&self) -> u64 {
        let items = self.db.history(&self.key).unwrap_or_default();
        items.last().map_or(0, |item| item.seq)
    }

    /// The last one alone without `after`.
    fn given(&self, after: Option<u64>) -> Result<Vec<(u64, Exchange)>, String> {
        let items = self.db.history(&self.key).map_err(unreadable)?;
        let entries = self.db.entries(&self.key).map_err(unreadable)?;
        let source = |item| psys_kit::evidence::source(&self.key, item, &entries.origins);
        let standing = |item: &&Item| !entries.withdrawn.contains(&item.seq);
        let lines: Vec<_> = items.iter().filter(standing).collect();
        // An answer that was cut off, held back or is still being worked on was
        // never given. An older one is no longer what the person replies to.
        let given = |run| {
            entries.items.iter().any(|item| {
                item.run == run
                    && matches!(&item.event, Entry::Ended { why, .. } if why == "Answer")
            })
        };
        let (mut all, mut runs) = (vec![], vec![]);
        for (at, item) in lines.iter().enumerate().rev() {
            if after.is_some_and(|after| item.seq <= after) {
                break;
            }
            let Entry::Answer { answer, .. } = &item.event else {
                continue;
            };
            let text = answer.blocks.iter().filter_map(|block| match block {
                Block::Text(text) => Some(text.as_str()),
                _ => None,
            });
            let text: String = text.collect();
            // Only the last words of a turn are its answer.
            if text.trim().is_empty() || runs.contains(&item.run) {
                continue;
            }
            runs.push(item.run);
            if matches!(answer.end, Some(Stop::Done) | None) && given(item.run) {
                let mut said = Exchange {
                    answer: text,
                    at: item.at,
                    asked: String::new(),
                    sources: vec![source(item)],
                };
                let asked = lines[..at].iter().rev().find_map(|item| match &item.event {
                    Entry::Words(message) => Some((item, message.text.clone())),
                    _ => None,
                });
                if let Some((item, text)) = asked {
                    said.asked = self.exclusions.receipt(text).unwrap_or_default();
                    said.sources.push(source(item));
                }
                all.push((item.seq, said));
            }
            if after.is_none() {
                break;
            }
        }
        all.reverse();
        Ok(all)
    }
}

impl Conversation for Talk {
    fn parent(&self) -> Option<String> {
        let entries = self.db.current(&self.key).ok()?;
        entries.origins.last().map(|(_, key)| key.name.clone())
    }

    fn latest(&self) -> Result<Option<SourceRef>, String> {
        let entries = self.db.current(&self.key).map_err(unreadable)?;
        let last = entries.items.iter().rfind(words);
        Ok(last.map(|item| psys_kit::evidence::source(&self.key, item, &entries.origins)))
    }

    fn answered(&self) -> Result<Option<String>, String> {
        Ok(self.exchange()?.map(|said| said.answer))
    }

    fn notes(&self) -> Result<Vec<(String, Note)>, String> {
        self.db
            .shown(&self.key)
            .map(|shown| shown.notes)
            .map_err(unreadable)
    }

    /// The kits the model opened. One the person has not answered yet, or whose
    /// lines they withdrew, teaches nothing.
    fn switches(&self, since: Option<&str>) -> Result<Vec<Switched>, String> {
        let entries = self.db.entries(&self.key).map_err(unreadable)?;
        let lines = entries.items.iter().filter(words);
        let lines: Vec<_> = lines
            .map(|item| psys_kit::evidence::source(&self.key, item, &entries.origins).id)
            .collect();
        let at = |wanted: &str| lines.iter().position(|id| id == wanted);
        let current = |first: &SourceRef| match since {
            Some(since) => at(since).is_some_and(|since| at(&first.id) > Some(since)),
            None => true,
        };
        let said = |said: psys_kit::contexts::Said| Said {
            source: said.source,
            text: said.text,
        };
        Ok(psys_kit::contexts::switches(&entries, &self.key)
            .into_iter()
            .filter_map(|switch| {
                Some(Switched {
                    to: switch.kit,
                    before: said(switch.before?),
                    after: said(switch.after?),
                })
            })
            .filter(|switch: &Switched| current(&switch.before.source))
            .collect())
    }

    /// A withdrawn line keeps its place in the history without its words. Leave
    /// it out, because citing it voids every answer. Exclusions apply again.
    fn moment(&self) -> Result<Moment, &'static str> {
        const UNREADABLE: &str = "Cannot read this conversation.";
        let items = self.db.history(&self.key).map_err(|_| UNREADABLE)?;
        let entries = self.db.entries(&self.key).map_err(|_| UNREADABLE)?;
        let last = items.iter().rfind(words);
        let answering = last.is_some_and(|last| {
            !entries
                .items
                .iter()
                .any(|i| i.run == last.run && matches!(i.event, Entry::Ended { .. }))
        });
        let mut lines = vec![];
        let mut sources = vec![];
        let standing = |item: &&Item| !entries.withdrawn.contains(&item.seq);
        for item in items.iter().rev().filter(standing) {
            let (who, text): (String, String) = match &item.event {
                Entry::Words(message) => {
                    // Several people may write here. The judge has to tell them apart.
                    let other = message.speaker.as_ref().filter(|by| !by.owner);
                    let who = other.map(|by| format!("another person, {}", by.label()));
                    (who.unwrap_or_else(|| "person".into()), message.text.clone())
                }
                Entry::Answer { answer, .. } => {
                    let text = answer.blocks.iter().filter_map(|block| match block {
                        Block::Text(text) => Some(text.as_str()),
                        _ => None,
                    });
                    ("agent".into(), text.collect())
                }
                _ => continue,
            };
            let Some(text) = self
                .exclusions
                .receipt(text)
                .filter(|t| !t.trim().is_empty())
            else {
                continue;
            };
            let short: String = text.chars().take(CHARS).collect();
            lines.push(format!("{who}: {short:?}"));
            sources.push(psys_kit::evidence::source(
                &self.key,
                item,
                &entries.origins,
            ));
            if lines.len() == LINES {
                break;
            }
        }
        lines.reverse();
        Ok(Moment {
            through: items.last().map_or(0, |item| item.seq),
            answering,
            lines,
            sources,
            spoke: last.map(|item| item.at),
        })
    }
}

/// The product's dedicated judge or, without one, the background model.
#[derive(Clone)]
pub(crate) struct Bench {
    pub judge: Judge,
    /// The latest call for this engine. Memory asks the same judge.
    pub last: Last,
}

impl Judges for Bench {
    fn snapshot(
        &self,
        visibility: String,
        sources: Vec<SourceRef>,
    ) -> (JudgmentScope, Box<dyn JudgmentOutlet>) {
        self.judge.snapshot_noting(visibility, sources, &self.last)
    }

    fn min_confidence(&self) -> f32 {
        CONFIDENCE
    }
}
