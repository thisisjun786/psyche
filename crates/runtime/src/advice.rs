// SPDX-License-Identifier: MIT
//! Observations for a host evaluating judgments alongside its current rules.
//! No result from the advisor goes into the reducer, permission gate or journal.
pub use psyche_compact::{RetentionCandidate, RetentionScore, Unfinished};
pub use psyche_loop::Why;
use psyche_types::{Block, Call, Entry, How, Item, RunId, SessionKey, Stop};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Site {
    Worker,
    Tier,
    Effort,
    Shape,
    Grounding,
    Completion,
    ToolObjection,
    UnexpectedStop,
    Retention,
    FreeTurn,
    Reaction,
    Continuation,
    Location,
}

/// Paired evaluation metadata from the host, never from the judgment provider.
/// Each arm identifies the writing model and its budget in the same units.
#[derive(Clone, Copy, Debug)]
pub struct Comparison<'a> {
    pub site: Site,
    pub baseline: (&'a str, u64),
    pub candidate: (&'a str, u64),
    pub won: bool,
    pub regressions: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Recommendation,
    Ranking,
    Warning,
}

impl Site {
    pub fn mode(self) -> Mode {
        match self {
            Self::Worker | Self::Tier | Self::Effort | Self::Shape => Mode::Recommendation,
            Self::Retention | Self::FreeTurn | Self::Reaction | Self::Continuation => Mode::Ranking,
            Self::Grounding
            | Self::Completion
            | Self::ToolObjection
            | Self::UnexpectedStop
            | Self::Location => Mode::Warning,
        }
    }

    /// Eligibility only. A winning evaluation does not itself enable a branch.
    pub fn eligible(self, comparison: Option<&Comparison<'_>>) -> bool {
        comparison.is_some_and(|c| {
            c.site == self
                && c.won
                && c.regressions == 0
                && !c.baseline.0.trim().is_empty()
                && c.baseline == c.candidate
        })
    }
}

#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub session: &'a SessionKey,
    pub run: RunId,
    pub through: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Warning {
    RecheckAnswer,
    ToolObjection { act: u64 },
    UnexpectedStop { why: Why, score: Option<u8> },
}

/// A durable tool result. A provider call id can be reused, a sequence cannot.
#[derive(Clone, Copy, Debug)]
pub struct Evidence<'a> {
    pub seq: u64,
    pub tool: &'a str,
    pub how: How,
}

#[derive(Default)]
pub struct Assessment {
    /// Grounding conflict with the authorized sources.
    pub mismatch: bool,
    /// Result sequences needed to support the proposed completion claims.
    pub claimed_results: Vec<u64>,
    /// A semantic execution claim without a matching receipt.
    pub unsupported: bool,
}

impl Assessment {
    pub fn recheck(&self, answer: &str, evidence: &[Evidence<'_>]) -> bool {
        if self.mismatch || self.unsupported {
            return true;
        }
        if !self.claimed_results.is_empty() {
            return self
                .claimed_results
                .iter()
                .any(|seq| !evidence.iter().any(|e| e.seq == *seq && e.how == How::Done));
        }
        // Without claim-specific links, avoid using an unrelated successful
        // read as proof that a command ran or a message was delivered.
        answer.split(['.', '!', '\n']).any(|sentence| {
            let sentence = sentence.trim().to_ascii_lowercase();
            if sentence.ends_with('?') {
                return false;
            }
            let words = sentence
                .strip_prefix("i ")
                .or_else(|| sentence.strip_prefix("we "))
                .unwrap_or(&sentence);
            let words = words.strip_prefix("have ").unwrap_or(words);
            if words.starts_with("ran out ") {
                return false;
            }
            let verb = words.split([' ', ':', ',']).next().unwrap_or_default();
            let supports = |tools: &[&str]| {
                evidence
                    .iter()
                    .any(|e| e.how == How::Done && tools.contains(&e.tool))
            };
            match verb {
                "ran" | "executed" => !supports(&["shell", "run", "execute"]),
                "sent" => !supports(&["send", "notify"]),
                "saved" => !supports(&["write", "edit", "save"]),
                "deployed" => !supports(&["deploy", "shell"]),
                "done" | "completed" | "finished" => {
                    evidence.is_empty() || evidence.iter().any(|e| e.how != How::Done)
                }
                _ => false,
            }
        })
    }
}

/// Independent of advice. The host supplies the remaining token allowance
/// and the complete set of verified obligations at each cut.
pub type Outstanding = dyn Fn(Context<'_>) -> (u64, Vec<Unfinished>) + Send + Sync;

/// Local, nonblocking host hooks. Use only assessments for this session and
/// journal frontier. Do not run network calls on the session writer.
pub trait Advisor: Send + Sync {
    fn assess(&self, _: Context<'_>, _: &str, _: &[Evidence<'_>]) -> Assessment {
        Assessment::default()
    }
    fn object(&self, _: Context<'_>, _: &Call) -> bool {
        false
    }
    /// Rank unexpected terminations for follow-up. Normal waits and
    /// intentional stops never reach this hook.
    fn stop_score(&self, _: Context<'_>, _: Why) -> Option<u8> {
        None
    }
    fn retention(&self, _: Context<'_>, _: &RetentionCandidate) -> Option<u8> {
        None
    }
    fn ranked(&self, _: Context<'_>, _: &[RetentionScore]) {}
    fn warn(&self, context: Context<'_>, warning: Warning);
}

pub(crate) fn results(items: &[Item], run: RunId) -> Vec<Evidence<'_>> {
    let mut calls = HashMap::new();
    let mut results = vec![];
    for item in items.iter().filter(|i| i.run == run) {
        match &item.event {
            // Drop earlier receipts but keep unanswered proposals. A Pending
            // slot can span a new message. The journal prevents id reuse
            // until its LateTool or ChildSettled consumes that slot.
            Entry::Placed(_) => results.clear(),
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                for block in &answer.blocks {
                    if let Block::Call { id, tool, .. } = block {
                        calls.insert(id, tool.as_str());
                    }
                }
            }
            entry => {
                let (id, how) = match entry {
                    Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. } => {
                        (id, *how)
                    }
                    Entry::ChildSettled(end) => (&end.call_id, crate::live::child_outcome(end.how)),
                    _ => continue,
                };
                if let Some(tool) = calls.remove(id) {
                    results.push(Evidence {
                        seq: item.seq,
                        tool,
                        how,
                    });
                }
            }
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use psyche_types::{Answer, At, ChildHow, ChildSettled, Json};

    fn item(seq: u64, event: Entry) -> Item {
        Item {
            seq,
            run: RunId(1),
            event,
            revision: 1,
            at: At(0),
        }
    }

    fn proposal(seq: u64, tool: &str) -> Item {
        item(
            seq,
            Entry::Answer {
                request: seq,
                attempt: 1,
                answer: Answer {
                    blocks: vec![Block::Call {
                        id: "review".into(),
                        tool: tool.into(),
                        item_id: None,
                        args: Json("{}".into()),
                    }],
                    end: Some(Stop::Calls),
                    native_stop: None,
                },
            },
        )
    }

    #[test]
    fn pending_calls_survive_new_words_and_settle_before_id_reuse() {
        let id = || "review".to_owned();
        let items = [
            proposal(1, "read"),
            item(2, Entry::Pending { id: id() }),
            item(3, Entry::Placed(psyche_types::MessageId(2))),
            item(
                4,
                Entry::LateTool {
                    id: id(),
                    how: How::Done,
                    text: "ok".into(),
                    view: 0..2,
                },
            ),
            proposal(5, "shell"),
            item(
                6,
                Entry::ToolResult {
                    id: id(),
                    how: How::Failed,
                    text: "no".into(),
                    view: 0..2,
                },
            ),
        ];
        let evidence = results(&items, RunId(1));
        assert_eq!(
            evidence
                .iter()
                .map(|e| (e.seq, e.tool, e.how))
                .collect::<Vec<_>>(),
            [(4, "read", How::Done), (6, "shell", How::Failed)]
        );
        let claim = Assessment {
            claimed_results: vec![4],
            ..Default::default()
        };
        assert!(!claim.recheck("Review read.", &evidence));
        assert!(claim.recheck("Review read.", &results(&items[..3], RunId(1))));
    }

    #[test]
    fn delegated_claims_need_a_successful_settlement_in_this_run() {
        let run = RunId(1);
        let call = proposal(1, "delegate");
        let claim = Assessment {
            claimed_results: vec![2],
            ..Default::default()
        };
        for how in [
            ChildHow::Done,
            ChildHow::Failed,
            ChildHow::Unknown,
            ChildHow::Blocked,
            ChildHow::Cut,
        ] {
            let settled = item(
                2,
                Entry::ChildSettled(ChildSettled {
                    call_id: "review".into(),
                    how,
                    result: "report".into(),
                }),
            );
            let items = [call.clone(), settled];
            let evidence = results(&items, run);
            assert_eq!(evidence.len(), 1);
            assert_eq!(
                claim.recheck("Review done.", &evidence),
                how != ChildHow::Done
            );
            assert!(claim.recheck("Review done.", &results(&items, RunId(2))));
        }
    }
}
