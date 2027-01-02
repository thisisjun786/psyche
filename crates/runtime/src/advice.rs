// SPDX-License-Identifier: AGPL-3.0-only
//! Observations for a host evaluating judgments alongside its current rules.
//! No result from the advisor goes into the reducer, permission gate or journal.
pub use crate::compact::{RetentionCandidate, RetentionScore, Unfinished};
pub use psys_loop::Why;
use psys_types::{Block, Call, Entry, How, Item, Kind, RunId, SessionKey, Stop};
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
    Recall,
    EvidenceSelection,
    Skill,
    Delegation,
    Correction,
    ClaimConflict,
    TurnAction,
}

/// Scores come from the host's rubric. A point gained on one case
/// cannot compensate for a regression on another.
#[derive(Clone, Copy, Debug)]
pub struct Comparison {
    site: Site,
    matched: bool,
    improvements: usize,
    regressions: usize,
}

impl Comparison {
    /// Each pair scores the rule and the recommendation on the same case,
    /// in that order. Higher is better. Both arms must use the same writer
    /// and token allowance.
    pub fn paired(
        site: Site,
        baseline: (&str, u64),
        candidate: (&str, u64),
        scores: impl IntoIterator<Item = (u32, u32)>,
    ) -> Self {
        let mut result = Self {
            site,
            matched: baseline == candidate && !baseline.0.trim().is_empty() && baseline.1 > 0,
            improvements: 0,
            regressions: 0,
        };
        for (rule, advice) in scores {
            result.improvements += usize::from(advice > rule);
            result.regressions += usize::from(advice < rule);
        }
        result
    }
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
            Self::Worker
            | Self::Tier
            | Self::Effort
            | Self::Shape
            | Self::Skill
            | Self::Delegation
            | Self::TurnAction => Mode::Recommendation,
            Self::Retention
            | Self::FreeTurn
            | Self::Reaction
            | Self::Continuation
            | Self::Recall
            | Self::EvidenceSelection => Mode::Ranking,
            Self::Grounding
            | Self::Completion
            | Self::ToolObjection
            | Self::UnexpectedStop
            | Self::Location
            | Self::Correction
            | Self::ClaimConflict => Mode::Warning,
        }
    }

    /// Eligibility only. A winning evaluation does not itself enable a branch.
    pub fn eligible(self, comparison: Option<&Comparison>) -> bool {
        comparison.is_some_and(|c| {
            c.site == self && c.matched && c.improvements > 0 && c.regressions == 0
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
    /// What the host says a tool of this name does.
    pub kind: Kind,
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

/// What a sentence says was done, as far as its plain wording tells.
#[derive(Clone, Copy)]
enum Claimed {
    /// Something went out or was kept.
    Act,
    /// A command ran.
    Run,
    /// The work is finished.
    Work,
}

impl Claimed {
    fn english(sentence: &str) -> Option<Self> {
        let words = sentence
            .strip_prefix("i ")
            .or_else(|| sentence.strip_prefix("we "))
            .unwrap_or(sentence);
        let words = words.strip_prefix("have ").unwrap_or(words);
        if words.starts_with("ran out ") {
            return None;
        }
        let mut words = words.split([' ', ':', ',']);
        let verb = words.next().unwrap_or_default();
        // "Saved is a word" speaks about something else.
        if matches!(words.next(), Some("is" | "are" | "was" | "were")) {
            return None;
        }
        match verb {
            "sent" | "saved" | "deployed" => Some(Self::Act),
            "ran" | "executed" => Some(Self::Run),
            "done" | "completed" | "finished" | "fixed" => Some(Self::Work),
            _ => None,
        }
    }

    /// The verb ends a Korean sentence, and who did it is often left out. Somebody
    /// else, another time or quoted words are no claim about this turn.
    fn korean(sentence: &str) -> Option<Self> {
        const ENDINGS: [&str; 4] = ["습니다", "어요", "어", "음"];
        const ACTS: [&str; 7] = [
            "보냈",
            "전송했",
            "발송했",
            "저장했",
            "배포했",
            "푸시했",
            "커밋했",
        ];
        const RUNS: [&str; 3] = ["실행했", "돌렸", "돌려봤"];
        const WORKS: [&str; 6] = ["완료했", "끝냈", "마쳤", "수정했", "고쳤", "해결했"];
        const SELF: [&str; 8] = [
            "제가",
            "저희가",
            "내가",
            "우리가",
            "저는",
            "저희는",
            "나는",
            "우리는",
        ];
        const EARLIER: [&str; 8] = [
            "어제", "지난", "이전", "아까", "앞서", "전에", "예전", "아직",
        ];
        let sentence = sentence.trim_end_matches(|c: char| !c.is_alphanumeric());
        let (before, verb) = match sentence.rsplit_once(char::is_whitespace) {
            Some((before, verb)) => (before, verb),
            None => ("", sentence),
        };
        let stem = ENDINGS.iter().find_map(|end| verb.strip_suffix(end))?;
        let other = |word: &str| {
            let marked = word.ends_with(['이', '가', '은', '는']) || word.ends_with("께서");
            // "이번에는", "서버에서는" and "이 파일" name no actor.
            let place = ["에는", "에서는", "로는"]
                .iter()
                .any(|end| word.ends_with(end));
            let actor = marked && !place && word != "이" && !SELF.contains(&word);
            actor || matches!(word, "안" | "못")
        };
        if before.split_whitespace().any(other)
            || EARLIER.iter().any(|when| sentence.contains(when))
            || before.contains(['"', '“', '\''])
        {
            return None;
        }
        let any = |stems: &[&str]| stems.iter().any(|known| stem.ends_with(known));
        if any(&ACTS) {
            Some(Self::Act)
        } else if any(&RUNS) {
            Some(Self::Run)
        } else {
            any(&WORKS).then_some(Self::Work)
        }
    }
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
            let claimed = Claimed::english(&sentence).or_else(|| Claimed::korean(&sentence));
            match claimed {
                // Any tool that does more than look can have done it, whatever
                // the host calls it. A shell sends and saves as well.
                Some(Claimed::Act) => !evidence
                    .iter()
                    .any(|e| e.how == How::Done && e.kind != Kind::Read),
                // "I ran the tests and they fail" is a true report.
                Some(Claimed::Run) => !evidence
                    .iter()
                    .any(|e| matches!(e.how, How::Done | How::Failed) && e.kind != Kind::Read),
                // A failure can be ordinary, such as a search that finds nothing.
                // Without any call the work can be the text itself, such as a
                // translation.
                Some(Claimed::Work) if evidence.is_empty() => false,
                Some(Claimed::Work) => {
                    evidence.iter().all(|e| e.how != How::Done)
                        || evidence.iter().any(|e| e.how == How::Unknown)
                }
                None => false,
            }
        })
    }
}

/// Independent of advice. The host supplies the remaining token allowance
/// and the complete set of verified obligations at each cut.
pub type Outstanding = dyn Fn(Context<'_>) -> (u64, Vec<Unfinished>) + Send + Sync;

/// A read-only view of one committed placement, before the writing call.
/// Child sessions do not receive the parent's observer.
pub struct TurnEvidence<'a> {
    pub context: Context<'a>,
    pub words: &'a str,
    pub notes: Vec<&'a psys_types::Note>,
    /// The message and the originals behind its notes. Recheck these for
    /// withdrawal before sending any of the text elsewhere.
    pub sources: Vec<psys_types::SourceRef>,
    pub health: &'a crate::RunHealth,
}

pub trait TurnObserver: Send + Sync {
    fn observe<'a>(
        &'a self,
        turn: TurnEvidence<'a>,
        cancel: &'a psys_types::Cancel,
    ) -> psys_outlets::BoxFuture<'a, ()>;
}

/// Local, nonblocking host hooks. Use only assessments for this session and
/// journal frontier. Do not run network calls on the session writer. A host
/// that asks a model starts that from a hook and tells its answer later.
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

pub(crate) fn results(
    items: &[Item],
    run: RunId,
    classify: impl Fn(&str) -> Kind,
) -> Vec<Evidence<'_>> {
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
                        kind: classify(tool),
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
    use psys_types::{Answer, At, ChildHow, ChildSettled, Json};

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
            item(3, Entry::Placed(psys_types::MessageId(2))),
            item(
                4,
                Entry::LateTool {
                    id: id(),
                    how: How::Done,
                    text: "ok".into(),
                    view: 0..2,
                    from: vec![],
                    gaps: Vec::new(),
                    repeats: Vec::new(),
                    files: Vec::new(),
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
                    from: vec![],
                    gaps: Vec::new(),
                    repeats: Vec::new(),
                    files: Vec::new(),
                },
            ),
        ];
        let evidence = results(&items, RunId(1), |_| Kind::Read);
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
        assert!(claim.recheck(
            "Review read.",
            &results(&items[..3], RunId(1), |_| Kind::Read)
        ));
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
            let evidence = results(&items, run, |_| Kind::Child);
            assert_eq!(evidence.len(), 1);
            assert_eq!(
                claim.recheck("Review done.", &evidence),
                how != ChildHow::Done
            );
            assert!(claim.recheck("Review done.", &results(&items, RunId(2), |_| Kind::Child)));
        }
    }
}
