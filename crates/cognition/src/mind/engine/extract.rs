// SPDX-License-Identifier: MIT
use super::{
    Engine, VERSION, Work, error,
    ledger::{Ledger, claim_record, omitted, parts},
    moment, record,
};
use crate::mind::{
    claim::{Moment, Ref},
    form::{self, Draft, Model},
    ports::Said,
};
use psyche_outlets::{
    Json, Owner,
    commit::Proposal,
    outlets::SourceRef,
    run::{Asked, Private, WorkerError},
};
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

fn decode(answer: &Json) -> Result<Value, WorkerError> {
    serde_json::from_str(&answer.0).map_err(|_| error("unreadable extraction"))
}

fn model(run: &Private) -> Model<'_> {
    Model {
        owner: &run.owner,
        model: &run.model,
        effort: &run.effort,
    }
}

fn one(
    chunk: &form::Chunk<'_>,
    run: &Private,
    item: &Value,
    at: Moment,
) -> Result<Draft, WorkerError> {
    let answer = Json(json!({"claims":[item]}).to_string());
    chunk
        .read(
            &model(run),
            &Asked {
                run,
                answer: &answer,
            },
            at,
        )
        .map_err(|_| error("invalid draft"))
}

fn form_reply(
    coverage: &Coverage,
    index: usize,
    at: Moment,
    asked: &Asked<'_>,
) -> Result<Vec<Proposal>, WorkerError> {
    let reply = decode(asked.answer)?;
    let items = reply["claims"]
        .as_array()
        .filter(|a| a.len() <= 64)
        .ok_or_else(|| error("invalid claims"))?;
    let lines = &coverage.snapshot;
    let chunks = form::chunks(lines, coverage.start, false);
    let chunk = chunks.get(index).ok_or_else(|| error("missing chunk"))?;
    let mut out = vec![];
    let mut dropped = vec![];
    let mut used = HashSet::new();
    for (position, item) in items.iter().enumerate() {
        if coverage.already_kept(item) {
            continue;
        }
        let draft = one(chunk, asked.run, item, at)?;
        if draft.checks().is_empty() {
            let result = draft.finish(&[]).map_err(|_| error("incomplete draft"))?;
            for claim in result.claims {
                used.extend(claim.evidence.iter().map(|q| q.line.clone()));
                out.push(claim_record(&claim));
            }
            for d in result.coverage.dropped {
                let id = d
                    .line
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|n| lines.get(n))
                    .map(|l| &l.source);
                dropped.push(json!({"item":position,"line":id,"reason":d.reason}));
            }
        } else {
            let line = item["line"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .and_then(|n| n.checked_sub(1))
                .and_then(|n| lines.get(n))
                .ok_or_else(|| error("unknown evidence"))?;
            used.insert(line.source.clone());
            let doubt = Doubt {
                line: line.source.clone(),
                item: item.clone(),
                learned_at: (at.0 < 0).then_some(at),
            };
            out.push(Proposal {
                kind: super::kind::DOUBT.into(),
                at: psyche_outlets::At(u64::try_from(at.0).unwrap_or_default()),
                made_from: vec![(&line.source).into()],
                body: Json(json!(doubt).to_string()),
            });
        }
    }
    let Coverage { ids, context, .. } = coverage;
    let undrawn: Vec<_> = ids.iter().filter(|r| !used.contains(*r)).collect();
    let mut body = json!({"ids":ids,"context":context,"undrawn":undrawn,"dropped":dropped});
    note_joint_evidence(&mut body, &out);
    out.push(Proposal {
        kind: super::kind::LEFT_OUT.into(),
        body: Json(body.to_string()),
        at: psyche_outlets::At(u64::try_from(at.0).unwrap_or_default()),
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
    // The decoder retains the entire stretch to reconstruct chunk boundaries.
    #[serde(skip)]
    pub snapshot: Arc<[Said]>,
    #[serde(skip)]
    start: usize,
    #[serde(skip)]
    kept: Vec<(Ref, String)>,
    #[serde(default)]
    undrawn: Vec<Ref>,
    #[serde(default)]
    joint: Vec<Vec<Ref>>,
    #[serde(default)]
    context: Vec<Ref>,
    ids: Vec<Ref>,
}

impl Coverage {
    pub(super) fn gave_up(&self, basis: &[SourceRef]) -> Proposal {
        let basis: Vec<_> = basis.iter().map(Ref::from).collect();
        Proposal {
            kind: super::kind::LEFT_OUT.into(),
            at: psyche_outlets::At(0),
            made_from: vec![],
            body: Json(
                json!({
                    "reason":"gave_up", "basis":basis, "context":self.context,
                    "ids":self.ids, "undrawn":self.ids, "dropped":[]
                })
                .to_string(),
            ),
        }
    }
}

fn draw_context(lines: &[Said], input: &Value) -> Result<Vec<Ref>, WorkerError> {
    let count = input["new"][0]["line"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .and_then(|n| n.checked_sub(1))
        .ok_or_else(|| error("missing first line"))?;
    let context = input["context_only"]
        .as_array()
        .ok_or_else(|| error("missing context"))?;
    // Only the leading background row can be non-contiguous.
    let background = context.first().is_some_and(|row| row["speaker"] == "");
    let start = count
        .checked_sub(context.len() - usize::from(background))
        .ok_or_else(|| error("invalid context"))?;
    let mut refs = Vec::with_capacity(context.len());
    if background {
        let row = lines[..start]
            .iter()
            .rev()
            .find(|l| l.speaker.is_empty())
            .ok_or_else(|| error("missing background"))?;
        refs.push(row.source.clone());
    }
    refs.extend(lines[start..count].iter().map(|l| l.source.clone()));
    Ok(refs)
}

impl Engine {
    fn model<'a>(&'a self, owner: &'a Owner) -> Model<'a> {
        Model {
            owner,
            model: &self.model,
            effort: super::EFFORT,
        }
    }

    pub(super) async fn form(
        &self,
        owner: &Owner,
        ledger: &mut Ledger,
        mut ended: Vec<(SourceRef, psyche_outlets::At)>,
        width: usize,
    ) -> Result<Vec<Work>, WorkerError> {
        let mut work = vec![];
        // A withdrawal revises the stretch and shifts chunk boundaries. Only
        // re-partition unseen lines when starting a different revision.
        ended.retain(|(source, _)| !ledger.exhausted.contains(source));
        for mut talk in self.live_talks(owner, &ended).await? {
            let before = work.len();
            let id = talk.source.id.replace('%', "%25").replace('/', "%2F");
            let prefix = format!("{id}/{}/", talk.source.revision);
            let mut covered = HashSet::new();
            for &i in ledger.forms.get(&id).into_iter().flatten() {
                let row = &ledger.rows[i];
                if let Some(("form", key)) = parts(&row.key)
                    && !key.starts_with(&prefix)
                {
                    let body = decode(&row.proposal.body)?;
                    covered.extend(
                        serde_json::from_value::<Vec<Ref>>(body["ids"].clone())
                            .map_err(|_| error("invalid coverage"))?,
                    );
                }
            }
            // A revision can remove one side of a joint observation even
            // when the host has not withdrawn any original.
            if ledger.withdrawal != 0 || !covered.is_empty() {
                for (key, draw) in redraw::missing(ledger, &id, &talk.lines)? {
                    let subject = format!("{prefix}again/{key}");
                    let chunks = form::chunks(&draw.snapshot, draw.start, false);
                    let chunk = chunks.first().ok_or_else(|| error("missing redraw"))?;
                    work.push(self.draw(ledger, owner, &talk, &draw, subject, (0, chunk))?);
                    if work.len() == width {
                        return Ok(work);
                    }
                }
            }
            let lines: Arc<[Said]> = std::mem::take(&mut talk.lines)
                .into_iter()
                .filter(|l| !covered.contains(&l.source))
                .collect();
            for (index, chunk) in form::chunks(&lines, 0, false).iter().enumerate() {
                let subject = format!("{prefix}{index}");
                if ledger.finished("form", &subject) {
                    continue;
                }
                let draw = Coverage {
                    snapshot: lines.clone(),
                    ..Default::default()
                };
                work.push(self.draw(ledger, owner, &talk, &draw, subject, (index, chunk))?);
                if work.len() == width {
                    return Ok(work);
                }
            }
            if work.len() == before {
                ledger.exhausted.insert(talk.source);
            }
        }
        Ok(work)
    }

    fn draw(
        &self,
        ledger: &Ledger,
        owner: &Owner,
        talk: &super::follow::Talk,
        draw: &Coverage,
        subject: String,
        (index, chunk): (usize, &form::Chunk<'_>),
    ) -> Result<Work, WorkerError> {
        let lines = &draw.snapshot;
        let run = chunk.request(&self.model(owner));
        let input = decode(&Json(run.input.clone()))?;
        let context = draw_context(lines, &input)?;
        let mut basis = vec![talk.source.clone()];
        basis.extend(context.iter().map(SourceRef::from));
        let mut ids = vec![];
        for row in input["new"]
            .as_array()
            .ok_or_else(|| error("missing lines"))?
        {
            let n = row["line"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .and_then(|n| n.checked_sub(1))
                .ok_or_else(|| error("missing line number"))?;
            basis.push((&lines[n].source).into());
            ids.push(lines[n].source.clone());
        }
        let step = ledger.step(owner, format!("form/{VERSION}/{subject}"), basis);
        let coverage = Arc::new(Coverage {
            context,
            ids,
            snapshot: lines.clone(),
            start: draw.start,
            kept: draw.kept.clone(),
            joint: vec![],
            undrawn: vec![],
        });
        let at = talk.at;
        let draw = coverage.clone();
        let mut item = Work::ask(
            step,
            run,
            Box::new(move |asked| form_reply(&coverage, index, at, &asked[0])),
        );
        if let Work::Ask(pending) = &mut item {
            pending.draw = Some(draw);
        }
        Ok(item)
    }

    pub(super) async fn check(
        &self,
        owner: &Owner,
        ledger: &Ledger,
        width: usize,
    ) -> Result<Vec<Work>, WorkerError> {
        let mut work = vec![];
        let pending: Vec<_> = ledger
            .doubts
            .iter()
            .map(|&i| &ledger.rows[i])
            .filter(|r| !ledger.checked.contains(&r.seq))
            .collect();
        for group in pending.chunk_by(|a, b| a.key == b.key).take(width) {
            let row = group[0];
            let mut doubts = vec![];
            let mut basis = vec![];
            let mut ids = vec![];
            for r in group {
                let doubt: Doubt =
                    serde_json::from_str(&r.proposal.body.0).map_err(|_| error("invalid doubt"))?;
                doubts.push(doubt);
                ids.push(r.seq.to_string());
                basis.push(record(r.seq));
            }
            let coverage = ledger.rows[ledger.rows.partition_point(|r| r.seq < row.seq)..]
                .iter()
                .take_while(|r| r.key == row.key)
                .find(|r| r.proposal.kind == super::kind::LEFT_OUT)
                .ok_or_else(|| error("missing chunk coverage"))?;
            let Coverage {
                context, ids: new, ..
            } = serde_json::from_str(&coverage.proposal.body.0)
                .map_err(|_| error("bad chunk coverage"))?;
            let refs: Vec<_> = context.iter().cloned().chain(new).collect();
            let mut lines = self
                .view
                .lines(owner, &refs, 0)
                .await
                .map_err(|_| error("missing check context"))?;
            let fallen = self
                .seat
                .fallen(
                    &lines
                        .iter()
                        .map(|l| SourceRef::from(&l.source))
                        .collect::<Vec<_>>(),
                )
                .await
                .map_err(|_| error("uncertain check context"))?;
            lines.retain(|l| !fallen.iter().any(|f| f.id == l.source.id));
            lines.sort_by_key(|l| refs.iter().position(|r| *r == l.source));
            let learned_at = doubts[0]
                .learned_at
                .unwrap_or_else(|| moment(row.proposal.at));
            let mut items = vec![];
            let mut sources = vec![];
            for mut doubt in doubts {
                let index = lines
                    .iter()
                    .position(|l| l.source == doubt.line)
                    .ok_or_else(|| error("missing check source"))?;
                doubt.item["line"] = json!(index + 1);
                items.push(doubt.item);
                sources.push(SourceRef::from(&doubt.line));
            }
            basis.extend(lines.iter().map(|l| SourceRef::from(&l.source)));
            let step = ledger.step(owner, format!("check/2/{}", ids.join(",")), basis);
            let prefix = lines.partition_point(|l| context.contains(&l.source));
            let chunks = form::chunks(&lines, prefix, false);
            let chunk = chunks
                .first()
                .ok_or_else(|| error("check lost its source"))?;
            let run = chunk.request(&self.model(owner));
            let answer = Json(json!({"claims":items}).to_string());
            let draft = chunk
                .read(
                    &self.model(owner),
                    &Asked {
                        run: &run,
                        answer: &answer,
                    },
                    learned_at,
                )
                .map_err(|_| error("invalid doubts"))?;
            let [check] = draft.checks() else {
                work.push(Work::Ready(step, vec![omitted(&sources, "changed_check")]));
                continue;
            };
            work.push(Work::ask(
                step,
                check.clone(),
                Box::new(move |asked| {
                    let result = draft.finish(asked).map_err(|_| error("invalid verdict"))?;
                    let mut out: Vec<_> = result.claims.iter().map(claim_record).collect();
                    for d in result.coverage.dropped {
                        out.push(omitted(
                            std::slice::from_ref(&sources[d.item]),
                            "unsupported",
                        ));
                    }
                    for d in result.coverage.unreviewed {
                        out.push(omitted(
                            std::slice::from_ref(&sources[d.item]),
                            "unreviewed",
                        ));
                    }
                    Ok(out)
                }),
            ));
        }
        Ok(work)
    }
}
