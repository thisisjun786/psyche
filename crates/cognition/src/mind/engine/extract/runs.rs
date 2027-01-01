// SPDX-License-Identifier: AGPL-3.0-only
//! Short runs of one conversation that are read in one request. Each keeps its
//! own source, lines and time, so a withdrawal reaches only what rests on it.
use super::*;
use crate::mind::{claim::Claim, engine::follow::Progress, form::Acts};
use psys_outlets::past::LineGroup;

/// The name in a step key of runs that were read together.
const MANY: &str = "/many/";

/// Where each run stands in its conversation: the conversation, and how many
/// runs came before.
pub(super) struct Turns<'a>(pub HashMap<SourceRef, (&'a str, usize)>);

impl<'a> Turns<'a> {
    pub fn new(saved: &'a Progress, ended: &[Ended]) -> Self {
        let mut runs = HashMap::<&str, usize>::new();
        let turns = ended.iter().filter_map(|(source, _)| {
            let session = saved.session(source)?;
            let turn = runs.entry(session).or_default();
            *turn += 1;
            Some((source.clone(), (session, *turn)))
        });
        Self(turns.collect())
    }

    /// The last of these runs in each conversation.
    pub fn last<'b>(&self, ended: &'b [Ended]) -> HashMap<&'a str, &'b SourceRef> {
        let runs = ended.iter();
        runs.filter_map(|(source, _)| Some((self.0.get(source)?.0, source)))
            .collect()
    }
}

/// The cut and exchange of each line, or nothing for a flat history.
pub(super) fn line_groups(talk: &super::super::follow::Talk, lines: &[Said]) -> Vec<LineGroup> {
    let group = |line: &Said| talk.groups.get(&line.place).map(|(group, _)| *group);
    lines.iter().filter_map(group).collect()
}

/// A run with lines that are still to be read.
pub(super) struct Part {
    /// Every standing line, also those that were read.
    pub talk: super::super::follow::Talk,
    /// Its turn in the conversation.
    pub turn: usize,
    /// The lines still to be read.
    pub lines: Arc<[Said]>,
    pub lens: Lens,
    /// Which chunks of `lines` to read, and the key of each.
    pub chunks: Vec<(usize, String)>,
    /// The front of the key if others are read with it. None if it has to be
    /// read on its own.
    pub many: Option<String>,
    /// The runs it was joined from.
    pub runs: Option<Arc<Runs>>,
}

impl Part {
    /// Whether it takes only one request, which has room for others.
    pub fn short(&self) -> bool {
        self.many.is_some()
    }

    /// Whether `next` comes right after these and fits in the same request. A
    /// run in between that was read already ends the batch. Runs are then
    /// divided the same way in whatever order their receipts arrive.
    pub fn fit(parts: &[Self], next: &Self) -> bool {
        let Some(last) = parts.last() else {
            return true;
        };
        if last.turn + 1 != next.turn || last.talk.groups.is_empty() != next.talk.groups.is_empty()
        {
            return false;
        }
        let joined = Self::join(parts.iter().chain([next]));
        let groups = line_groups(&joined.talk, &joined.lines);
        form::grouped_chunks(&joined.lines, 0, false, &groups, &joined.lens).len() == 1
    }

    /// These runs as one. It has the source of the first and the time of the last.
    pub fn join<'a>(parts: impl IntoIterator<Item = &'a Self>) -> Self {
        let parts: Vec<_> = parts.into_iter().collect();
        let first = parts.first().expect("at least one run");
        let runs = Runs::new(&parts);
        let (source, lens) = (first.talk.source.clone(), first.lens.clone());
        let mut at = first.talk.at;
        let mut lines = Vec::new();
        let mut groups = HashMap::new();
        let mut acts = Acts::new();
        for part in parts {
            at = part.talk.at;
            acts.extend(part.talk.acts.clone());
            for line in part.lines.iter() {
                // Places are only unique within one read of the journal.
                let place = lines.len() as u64;
                if let Some(group) = part.talk.groups.get(&line.place) {
                    groups.insert(place, *group);
                }
                lines.push(Said {
                    place,
                    ..line.clone()
                });
            }
        }
        Self {
            talk: super::super::follow::Talk {
                source,
                at,
                lines: vec![],
                acts: Acts::new(),
                groups,
            },
            turn: 0,
            lines: lines.into(),
            lens: lens.with(acts),
            chunks: vec![],
            many: None,
            runs: Some(Arc::new(runs)),
        }
    }
}

/// The runs that one request reads.
pub(in crate::mind::engine) struct Runs {
    pub sources: Vec<Ref>,
    ends: HashMap<Ref, Moment>,
}

impl Runs {
    pub fn new(parts: &[&Part]) -> Self {
        let ends = parts.iter().flat_map(|part| {
            let lines = part.lines.iter();
            lines.map(|line| (line.source.clone(), part.talk.at))
        });
        Self {
            sources: parts.iter().map(|p| (&p.talk.source).into()).collect(),
            ends: ends.collect(),
        }
    }

    /// When the run that this claim rests on ended.
    pub fn learned(&self, claim: &Claim) -> Option<Moment> {
        let lines = claim.evidence.iter();
        lines.filter_map(|q| self.ends.get(&q.line)).max().copied()
    }

    /// Names the runs ahead of what was drawn from them. A reader that meets a
    /// claim then knows already which runs a change can take it from.
    pub fn header(&self) -> Proposal {
        Proposal {
            kind: super::super::kind::LEFT_OUT.into(),
            at: psys_outlets::At(0),
            made_from: vec![],
            body: Json(json!({"ids":[],"runs":self.sources}).to_string()),
        }
    }
}

/// The runs a record names if several were read together, and whether it also
/// says which of their lines are settled.
pub(in crate::mind::engine) fn together(
    key: &psys_outlets::commit::StepKey,
    body: &Json,
) -> Result<Option<(Vec<Ref>, bool)>, WorkerError> {
    #[derive(Deserialize)]
    struct Report {
        ids: Vec<Ref>,
        #[serde(default)]
        runs: Vec<Ref>,
    }
    if !key.0.starts_with("form/") || !key.0.contains(MANY) {
        return Ok(None);
    }
    let report: Report =
        serde_json::from_str(&body.0).map_err(|_| error("invalid form coverage"))?;
    Ok(Some((report.runs, !report.ids.is_empty())))
}
