// SPDX-License-Identifier: AGPL-3.0-only
use super::{
    Engine, VERSION, Work, error,
    follow::PAGE,
    ledger::{Ledger, claim_record, parts},
};
use crate::mind::{
    claim::{Moment, Ref},
    form::{self, ExtractSourceFilter, Lens, Model},
    ports::Said,
};
use psys_outlets::{Json, Owner, commit::Proposal, outlets::SourceRef, run::WorkerError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc};

mod redraw;

#[derive(Serialize, Deserialize)]
pub(super) struct Doubt {
    line: Ref,
    item: Value,
    // The unsigned proposal clock cannot carry a pre-1970 stretch end.
    #[serde(skip_serializing_if = "Option::is_none")]
    learned_at: Option<Moment>,
}

fn form_reply(
    coverage: &Coverage,
    chunk: &form::Chunk<'_>,
    at: Moment,
    answer: &Json,
    layers: bool,
) -> Result<Vec<Proposal>, WorkerError> {
    let lines = &coverage.snapshot;
    let result = chunk
        .read(answer, layers, at)
        .map_err(|_| error("invalid extraction"))?;
    let mut out = vec![];
    let mut used = HashSet::new();
    for claim in result.claims {
        let source = &claim.evidence[0].line;
        used.insert(source.clone());
        if !coverage
            .kept
            .iter()
            .any(|(id, text)| id == source && *text == claim.text)
        {
            out.push(claim_record(&claim));
        }
    }
    let dropped: Vec<_> = result
        .coverage
        .dropped
        .iter()
        .map(|d| {
            let id = d
                .line
                .and_then(|n| n.checked_sub(1))
                .and_then(|n| lines.get(n))
                .map(|l| &l.source);
            json!({"item":d.item,"line":id,"reason":d.reason})
        })
        .collect();
    let Coverage { ids, context, .. } = coverage;
    let undrawn: Vec<_> = ids.iter().filter(|r| !used.contains(*r)).collect();
    let mut body = json!({"ids":ids,"context":context,"undrawn":undrawn,"dropped":dropped});
    if !coverage.positions.is_empty() {
        body["positions"] = json!(coverage.positions);
    }
    if let Some(end) = coverage.partial {
        body["partial"] = json!(end);
    }
    note_joint_evidence(&mut body, &out);
    out.push(Proposal {
        kind: super::kind::LEFT_OUT.into(),
        body: Json(body.to_string()),
        at: psys_outlets::At(u64::try_from(at.0).unwrap_or_default()),
        made_from: vec![],
    });
    Ok(out)
}

// Joint claims can share a line with a separate observation. Remember which
// references belong together even after the seat has erased the claim.
pub(super) fn note_joint_evidence(body: &mut Value, rows: &[Proposal]) {
    let joint: Vec<_> = rows
        .iter()
        .filter(|p| p.kind == super::kind::CLAIM && p.made_from.len() > 1)
        .map(|p| p.made_from.iter().map(Ref::from).collect::<Vec<_>>())
        .collect();
    if !joint.is_empty() {
        body["joint"] = json!(joint);
    }
}

#[derive(Default, Deserialize)]
pub(super) struct Coverage {
    // The decoder resolves line numbers against the original request snapshot.
    #[serde(skip)]
    pub snapshot: Arc<[Said]>,
    #[serde(skip)]
    start: usize,
    /// The earlier run that supplied the context, if another one did.
    #[serde(skip)]
    from: Option<SourceRef>,
    #[serde(skip)]
    kept: Vec<(Ref, String)>,
    #[serde(default)]
    undrawn: Vec<Ref>,
    #[serde(default)]
    joint: Vec<Vec<Ref>>,
    #[serde(default)]
    context: Vec<Ref>,
    ids: Vec<Ref>,
    // The partition can change while these original positions stay fixed.
    #[serde(default)]
    positions: Vec<(u64, usize)>,
    // A single oversized line is committed in order. Only its final
    // fragment settles the source, even across a new stretch revision.
    partial: Option<usize>,
}

impl Coverage {
    /// Settle these lines without a claim.
    pub(super) fn left_out(&self, basis: &[SourceRef], reason: &str) -> Proposal {
        let basis: Vec<_> = basis.iter().map(Ref::from).collect();
        Proposal {
            kind: super::kind::LEFT_OUT.into(),
            at: psys_outlets::At(0),
            made_from: vec![],
            body: Json(
                json!({
                    "reason":reason, "basis":basis, "context":self.context,
                    "ids":self.ids, "undrawn":self.ids, "dropped":[], "partial":self.partial,
                    "positions":self.positions
                })
                .to_string(),
            ),
        }
    }
}

/// The filter that divided a conversation, from the rest of a step key. Keys
/// of single lines and redraws hold for every filter.
fn divided_by(key: &str) -> Option<ExtractSourceFilter> {
    match key.split('/').next()? {
        "batch" | "leaf" | "after" => Some(ExtractSourceFilter::All),
        name => name.parse().ok(),
    }
}

impl Engine {
    fn model<'a>(&'a self, owner: &'a Owner) -> Model<'a> {
        Model {
            owner,
            profile: &self.profiles.extract,
            layers: self.workspace.is_some(),
        }
    }

    pub(super) async fn form(
        &self,
        owner: &Owner,
        ledger: &mut Ledger,
        mut ended: Vec<(SourceRef, psys_outlets::At)>,
        width: usize,
    ) -> Result<Vec<Work>, WorkerError> {
        let mut work = vec![];
        // Leave no receipt, so that turning extraction on later reads these too.
        if self.sources == ExtractSourceFilter::None {
            return Ok(work);
        }
        let lens = Lens::new(self.sources, owner.agent());
        let every: Vec<_> = ended.clone();
        ended.retain(|(source, _)| !ledger.exhausted.contains(source));
        // The talks the last wave finished come first, then those for this wave. Double from
        // there, so a long finished history takes few passes over the journals.
        let mut size = width.saturating_mul(2).min(PAGE);
        let mut talks = Vec::new().into_iter();
        let mut rest = ended.as_slice();
        loop {
            let Some(mut talk) = talks.next() else {
                if rest.is_empty() {
                    break;
                }
                let (page, later) = rest.split_at(size.min(rest.len()));
                talks = self.standing_talks(owner, page).await?.into_iter();
                rest = later;
                size = (size * 2).min(PAGE);
                continue;
            };
            // Words that were withdrawn never come back.
            if talk.lines.is_empty() {
                ledger.exhausted.insert(talk.source);
                continue;
            }
            let before = work.len();
            let lens = lens.with(std::mem::take(&mut talk.acts));
            let id = talk.source.id.replace('%', "%25").replace('/', "%2F");
            let prefix = format!("{id}/{}/", talk.source.revision);
            // A later handoff can split an ended run without revising its
            // originals. Only reuse ordinal receipts for the same partition.
            // Across partitions the coverage rows below match exact sources.
            let groups_for = |lines: &[Said]| {
                lines
                    .iter()
                    .filter_map(|l| talk.groups.get(&l.place).map(|(group, _)| *group))
                    .collect::<Vec<_>>()
            };
            // Another filter divides the same lines differently. Neither its
            // ordinals nor ours from before its last step fit the lines left
            // now. Keyed apart, both count only through their coverage below.
            let mut sources = match self.sources {
                ExtractSourceFilter::All => String::new(),
                other => format!("{}/", other.name()),
            };
            let other = ledger.forms.get(&id).into_iter().flatten().rev();
            let other = other.map(|&i| &ledger.rows[i]).find(|row| {
                parts(&row.key)
                    .and_then(|(_, key)| divided_by(key.strip_prefix(&prefix)?))
                    .is_some_and(|filter| filter != self.sources)
            });
            if let Some(row) = other {
                sources.push_str(&format!("after/{}/", row.seq));
            }
            let batch = if talk.groups.is_empty() {
                format!("{prefix}{sources}batch/{}/", ledger.withdrawal)
            } else {
                talk.lines.sort_by_key(|l| talk.groups[&l.place].0.exchange);
                let cut = talk
                    .groups
                    .values()
                    .map(|(group, _)| group.after_cut)
                    .max()
                    .unwrap_or_default();
                format!("{prefix}{sources}leaf/{cut}/{}/", ledger.withdrawal)
            };
            let zero = format!("{prefix}0");
            let mut legacy_zero = false;
            let mut covered = HashSet::new();
            let mut partial = std::collections::HashMap::new();
            for &i in ledger.forms.get(&id).into_iter().flatten() {
                let row = &ledger.rows[i];
                if let Some(("form", key)) = parts(&row.key)
                    && !key.starts_with(&batch)
                    && !key.starts_with(&format!("{prefix}again/"))
                {
                    legacy_zero |= key == zero;
                    let report: Coverage = serde_json::from_str(&row.proposal.body.0)
                        .map_err(|_| error("invalid coverage"))?;
                    if let (Some(end), [source]) = (report.partial, report.ids.as_slice()) {
                        partial.insert(source.clone(), end);
                    } else {
                        covered.extend(report.ids);
                    }
                }
            }
            // A revision can remove one side of a joint observation even
            // when the host has not withdrawn any original.
            if ledger.withdrawal != 0 || !covered.is_empty() {
                for (key, draw) in redraw::missing(ledger, &id, &talk.lines)? {
                    let mut subject = format!("{prefix}again/{key}");
                    let chunks = form::grouped_chunks(
                        &draw.snapshot,
                        draw.start,
                        false,
                        &groups_for(&draw.snapshot),
                        &lens,
                    );
                    let next = chunks
                        .iter()
                        .find(|chunk| {
                            chunk.new_lines()[0].source == draw.snapshot[draw.start].source
                                // A line read in part under another filter can
                                // fit whole once it is shortened.
                                && chunk
                                    .fragment
                                    .as_ref()
                                    .is_none_or(|r| r.start == draw.partial.unwrap_or(0))
                        })
                        .ok_or_else(|| error("missing redraw"))?;
                    if let Some(end) = draw.partial {
                        subject.push_str(&format!("/fragment/{end}"));
                    }
                    work.push(self.draw(ledger, owner, &talk, &draw, subject, next)?);
                    if work.len() == width {
                        return Ok(work);
                    }
                }
            }
            // A direct correction has no coverage row. Its one-line
            // receipt still owns chunk zero, including pre-upgrade edits.
            let single = talk.lines.len() == 1 && !legacy_zero;
            if single && ledger.finished("form", &zero) {
                if work.len() == before {
                    ledger.exhausted.insert(talk.source);
                }
                continue;
            }
            let all = std::mem::take(&mut talk.lines);
            let lines: Arc<[Said]> = all
                .iter()
                .filter(|l| !covered.contains(&l.source))
                .cloned()
                .collect();
            for (index, chunk) in form::grouped_chunks(&lines, 0, false, &groups_for(&lines), &lens)
                .iter()
                .enumerate()
            {
                let subject = if single && chunk.fragment.is_none() {
                    zero.clone()
                } else {
                    format!("{batch}{index}")
                };
                if ledger.finished("form", &subject) {
                    continue;
                }
                if let Some(range) = &chunk.fragment
                    && partial
                        .get(&chunk.new_lines()[0].source)
                        .is_some_and(|end| range.end <= *end)
                {
                    continue;
                }
                let mut draw = Coverage {
                    snapshot: lines.clone(),
                    ..Default::default()
                };
                let (mut lead, mut from) = (Vec::new(), None);
                if index == 0 && chunk.fragment.is_none() {
                    (lead, from) = self.before(owner, &every, &talk, &all, &lines[0]).await?;
                    lead = chunk.lead(&lead);
                }
                if lead.is_empty() {
                    work.push(self.draw(ledger, owner, &talk, &draw, subject, chunk)?);
                } else {
                    draw.start = lead.len();
                    draw.from = from;
                    draw.snapshot = lead.into_iter().chain(lines.iter().cloned()).collect();
                    let chunk = chunk.behind(&draw.snapshot, draw.start);
                    work.push(self.draw(ledger, owner, &talk, &draw, subject, &chunk)?);
                }
                if work.len() == width {
                    return Ok(work);
                }
                if chunk.partial().is_some() {
                    break;
                }
            }
            if work.len() == before {
                ledger.exhausted.insert(talk.source);
            }
        }
        Ok(work)
    }

    /// The lines right before the first one that is still to be read: earlier
    /// ones of its run, or else the run before it in the same conversation, which
    /// is returned with them. None across a compaction, whose summary replaced
    /// them, and none that were withdrawn.
    async fn before(
        &self,
        owner: &Owner,
        ended: &[(SourceRef, psys_outlets::At)],
        talk: &super::follow::Talk,
        lines: &[Said],
        first: &Said,
    ) -> Result<(Vec<Said>, Option<SourceRef>), WorkerError> {
        let cut = |talk: &super::follow::Talk, line: &Said| {
            talk.groups
                .get(&line.place)
                .map(|(group, _)| group.after_cut)
        };
        let here = cut(talk, first);
        let at = lines.iter().position(|line| line.source == first.source);
        let earlier = &lines[..at.unwrap_or_default()];
        if !earlier.is_empty() {
            let same = earlier.iter().filter(|line| cut(talk, line) == here);
            return Ok((same.cloned().collect(), None));
        }
        let Some(run) = self.run_before(owner, ended, &talk.source)? else {
            return Ok(Default::default());
        };
        let Some(mut last) = self.standing_talks(owner, &[run]).await?.pop() else {
            return Ok(Default::default());
        };
        let mut lines = std::mem::take(&mut last.lines);
        if !last.groups.is_empty() {
            lines.sort_by_key(|line| last.groups[&line.place].0.exchange);
        }
        lines.retain(|line| cut(&last, line) == here);
        Ok((lines, Some(last.source)))
    }

    fn draw(
        &self,
        ledger: &Ledger,
        owner: &Owner,
        talk: &super::follow::Talk,
        draw: &Coverage,
        subject: String,
        chunk: &form::Chunk<'_>,
    ) -> Result<Work, WorkerError> {
        let lines = &draw.snapshot;
        let context: Vec<_> = chunk.context_lines().map(|l| l.source.clone()).collect();
        let ids: Vec<_> = chunk.new_lines().iter().map(|l| l.source.clone()).collect();
        let mut basis = vec![talk.source.clone()];
        basis.extend(draw.from.clone());
        basis.extend(context.iter().chain(&ids).map(SourceRef::from));
        let step = ledger.step(owner, format!("form/{VERSION}/{subject}"), basis);
        let coverage = Arc::new(Coverage {
            context,
            ids,
            positions: chunk
                .new_lines()
                .iter()
                .filter_map(|line| talk.groups.get(&line.place))
                .map(|(group, index)| (group.exchange, *index))
                .collect(),
            partial: chunk.partial(),
            snapshot: lines.clone(),
            start: draw.start,
            from: draw.from.clone(),
            kept: draw.kept.clone(),
            joint: vec![],
            undrawn: vec![],
        });
        if !chunk.has_shown() {
            // Nothing here may be read. Settle it without asking a model.
            let rows = vec![coverage.left_out(&step.basis, "source_filter")];
            return Ok(Work::Ready(step, rows));
        }
        let run = chunk.request(&self.model(owner));
        let at = talk.at;
        let replay = chunk.replay();
        let draw = coverage.clone();
        let layers = self.workspace.is_some();
        let mut item = Work::ask(
            step,
            run,
            Box::new(move |asked| {
                form_reply(
                    &coverage,
                    &replay(&coverage.snapshot),
                    at,
                    asked[0].answer,
                    layers,
                )
            }),
        );
        if let Work::Ask(pending) = &mut item {
            pending.draw = Some(draw);
        }
        Ok(item)
    }
}
