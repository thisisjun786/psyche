// SPDX-License-Identifier: AGPL-3.0-only
//! One shape for everything the mind keeps: who holds it, on what evidence, about when, and known since when.
use psys_outlets::outlets::SourceRef;
use serde::{Deserialize, Serialize};

/// Milliseconds since 1970, negative before it. People talk about years before the epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Moment(pub i64);

impl Moment {
    /// Shift only for calendar calculations. Stored instants stay in UTC.
    pub(super) fn local(self, offset: Option<i32>) -> Self {
        let delta = i64::from(offset.unwrap_or_default()) * 60_000;
        Self(self.0.saturating_add(delta))
    }
}

pub(super) fn offset_suffix(minutes: i32) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let n = minutes.unsigned_abs();
    format!("{sign}{:02}:{:02}", n / 60, n % 60)
}

/// When something held. `from` is included and `to` is not. `None` is unknown or still open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub from: Option<Moment>,
    pub to: Option<Moment>,
}

impl Span {
    pub(super) fn local(self, offset: Option<i32>) -> Self {
        Self {
            from: self.from.map(|t| t.local(offset)),
            to: self.to.map(|t| t.local(offset)),
        }
    }

    /// Convert local calendar boundaries back to UTC without closing open ends.
    pub(super) fn into_utc(self, offset: Option<i32>) -> Option<Self> {
        let delta = i64::from(offset.unwrap_or_default()) * 60_000;
        let bound = |at: Option<Moment>| match at {
            Some(t) => t.0.checked_sub(delta).map(|ms| Some(Moment(ms))),
            None => Some(None),
        };
        Some(Self {
            from: bound(self.from)?,
            to: bound(self.to)?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Ref {
    pub id: String,
    pub revision: u64,
}

/// The record with this number in the seat.
pub(super) fn record(seq: u64) -> Ref {
    Ref {
        id: format!("record:{seq}"),
        revision: 1,
    }
}

/// The number of a record. `None` for a source outside of the seat.
pub(super) fn number(id: &str) -> Option<u64> {
    id.strip_prefix("record:")?.parse().ok()
}

impl From<&SourceRef> for Ref {
    fn from(s: &SourceRef) -> Self {
        Self {
            id: s.id.clone(),
            revision: s.revision,
        }
    }
}

impl From<&Ref> for SourceRef {
    fn from(r: &Ref) -> Self {
        Self {
            id: r.id.clone(),
            revision: r.revision,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The speaker said it about their own world, or the host saw the outcome.
    Fact,
    /// Something that happened at a time.
    Event,
    /// Relayed by the holder from another source. `origin` names that source when it is known.
    Hearsay,
    /// What the holder thinks, likes or wants.
    Opinion,
    /// How an agent understands something, guesses included. It never stands in for a fact.
    Reading,
    /// The present account of one subject, made from other claims.
    Page,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// The world changed: the old claim was true until the new one began.
    Changed,
    /// It stopped holding and nothing took its place. The new claim says so, and its `held.from` is the end of the old.
    Ended,
    /// The old claim was never true. It stays as what was once believed.
    Corrected,
    /// Understood differently. Only for `Reading` and `Page`.
    Reread,
}

/// The exact words, as UTF-8 byte offsets in the original line. `end` is excluded.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Quote {
    pub line: Ref,
    pub start: u32,
    pub end: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Relation {
    pub subject: String,
    pub predicate: String,
    pub object: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Replaces {
    pub claim: Ref,
    pub why: Why,
}

/// Strength of the evidence, independent of an approval decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Low,
    Medium,
    High,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    /// Shared within the authenticated owner's knowledge base.
    #[default]
    Shared,
    /// For the named holder only.
    Private,
}

impl Visibility {
    fn shared(&self) -> bool {
        *self == Self::Shared
    }
}

/// Which conversations may recall a statement. It only matters where the host
/// separates workspaces. See [`super::workspace`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    /// Only the workspace where it was said. Also every unlabeled record.
    #[default]
    Workspace,
    /// The person's own habits, tastes and style, in every workspace.
    Personal,
}

impl Layer {
    fn workspace(&self) -> bool {
        *self == Self::Workspace
    }
}

/// Recorded by the host. A new edit does not grant delivery approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisionState {
    Edited,
    Approved,
}

/// One claim is one record, so that withdrawing one line takes only what rests on it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<Confidence>,
    #[serde(default, skip_serializing_if = "Visibility::shared")]
    pub visibility: Visibility,
    #[serde(default, skip_serializing_if = "Layer::workspace")]
    pub layer: Layer,
    /// Absent on ordinary statements and on legacy records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_state: Option<RevisionState>,
    /// Whose claim this is: a speaker's label or an agent.
    pub holder: String,
    /// The holder is neither the owner nor the agent, even if the name is the
    /// same. Absent on records from before this was kept.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub other: bool,
    pub origin: Option<String>,
    /// One sentence that can be understood alone.
    pub text: String,
    /// Only where the sentence really is a relation. The text always comes first.
    pub relation: Option<Relation>,
    /// Names of everyone and everything it is about, as written in the source.
    pub about: Vec<String>,
    pub held: Span,
    pub said_at: Option<Moment>,
    /// Minutes east of UTC at the source. Missing offsets use UTC for arithmetic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utc_offset_min: Option<i32>,
    /// The calendar that set `held`, only when it differs from the source's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_utc_offset_min: Option<i32>,
    pub learned_at: Moment,
    /// It happened in the simulated world. Whatever rests on such a claim is fiction too, and none of it is evidence
    /// about the real person, their work or a permission.
    pub fiction: bool,
    pub evidence: Vec<Quote>,
    /// Claims it was made from. Empty for what rests directly on words.
    pub derived_from: Vec<Ref>,
    pub replaces: Option<Replaces>,
}

impl Claim {
    pub fn shared(&self) -> bool {
        self.visibility == Visibility::Shared && self.kind != Kind::Reading
    }

    pub fn visible_to(&self, holder: &str) -> bool {
        self.shared() || (!holder.is_empty() && self.holder == holder)
    }

    /// The offset for showing `held`. `utc_offset_min` is for `said_at`.
    pub(super) fn held_offset(&self) -> Option<i32> {
        self.held_utc_offset_min.or(self.utc_offset_min)
    }

    /// Everything it rests on. If any of the claims it was made from falls, it falls and is made again from the rest.
    pub fn rests_on(&self) -> Vec<SourceRef> {
        let mut all: Vec<SourceRef> = self
            .evidence
            .iter()
            .map(|q| (&q.line).into())
            .chain(self.derived_from.iter().map(Into::into))
            .collect();
        all.sort();
        all.dedup();
        all
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    /// The later one takes the place of the earlier one, for this reason.
    Replaces(Why),
    /// The same thing said again. Both keep their evidence, and it counts once in a tally.
    Repeats,
    /// They conflict and nothing says which is right.
    Undecided,
    /// They look alike and both hold.
    Together,
}

/// How two claims stand to each other. A record of its own: neither claim is copied or edited, and when either is
/// withdrawn the verdict falls and the other stands as if it had never been compared.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Verdict {
    pub earlier: Ref,
    pub later: Ref,
    pub standing: Standing,
    /// Where the earlier one ends, for `Changed` and `Ended`. `None` leaves the end unknown.
    pub boundary: Option<Moment>,
    /// When the owner came to judge so. An answer as of an earlier time does not know this verdict.
    pub learned_at: Moment,
}

impl Verdict {
    pub fn rests_on(&self) -> Vec<SourceRef> {
        vec![(&self.earlier).into(), (&self.later).into()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Earlier versions marked standing requests. The mark means nothing now.
    #[test]
    fn a_claim_stored_with_the_retired_request_mark_still_reads() {
        let stored = |mark: Option<bool>| {
            let mut body = json!({"kind":"fact","holder":"Ada","origin":null,
                "text":"Use metric units.","relation":null,"about":[],
                "held":{"from":null,"to":null},"said_at":1,"learned_at":2,"fiction":false,
                "evidence":[{"line":{"id":"line","revision":1},"start":0,"end":17}],
                "derived_from":[],"replaces":null});
            if let Some(mark) = mark {
                body["always"] = json!(mark);
            }
            serde_json::from_value::<Claim>(body).unwrap()
        };
        assert_eq!(stored(Some(true)), stored(None));
        assert_eq!(stored(Some(false)), stored(None));
        assert!(json!(stored(Some(true))).get("always").is_none());
    }
}
