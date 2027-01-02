// SPDX-License-Identifier: AGPL-3.0-only
use super::{Kept, Owner, PgView, Ref, Said, Unsure, number, unsure};
use psys_cognition::mind::claim::{Moment, Verdict};
use psys_outlets::past::Of;
use serde_json::{Value, json};

pub(super) enum Read {
    Raw,
    Recall,
    Versions,
}

impl PgView {
    pub(super) async fn decisions(
        &self,
        owner: &Owner,
        seqs: &[u64],
    ) -> Result<Vec<(u64, Verdict)>, Unsure> {
        let ids = seqs
            .iter()
            .copied()
            .map(number)
            .collect::<Result<Vec<_>, _>>()?;
        self.rows(
            "SELECT (v.ref->>'id'),jsonb_build_object('earlier',v.earlier,'later',v.later,
                     'standing',v.standing,'boundary',v.boundary,'learned_at',v.learned_at)
             FROM psyche_atropos.edges e JOIN psyche_atropos.verdicts v USING(owner,ref)
             WHERE owner=$1 AND (e.earlier=ANY($2) OR e.later=ANY($2))
             ORDER BY split_part(v.ref->>'id',':',2)::numeric",
            &[&self.key(owner), &ids],
        )
        .await?
        .iter()
        .map(|r| {
            let id: &str = r.get(0);
            let n = id
                .strip_prefix("record:")
                .ok_or_else(|| unsure("invalid verdict reference"))?;
            Ok((
                n.parse().map_err(unsure)?,
                serde_json::from_value(r.get(1)).map_err(unsure)?,
            ))
        })
        .collect()
    }

    pub(super) async fn kept(
        &self,
        owner: &Owner,
        seqs: &[u64],
        mode: Read,
        cutoff: Option<Moment>,
    ) -> Result<Vec<Kept>, Unsure> {
        let ids = seqs
            .iter()
            .copied()
            .map(number)
            .collect::<Result<Vec<_>, _>>()?;
        let versions = matches!(mode, Read::Versions);
        let rows = self
            .rows(
                include_str!("history.sql"),
                &[
                    &self.key(owner),
                    &ids,
                    &versions,
                    &cutoff.map(|at| at.0),
                    &matches!(mode, Read::Recall),
                ],
            )
            .await?;
        let mut edges = Vec::new();
        let mut kept = rows
            .iter()
            .map(|r| {
                let seq = |n: i64| u64::try_from(n).map_err(unsure);
                let id = seq(r.get(0))?;
                if versions {
                    for child in r.get::<_, Vec<i64>>(5) {
                        edges.push((id, seq(child)?));
                    }
                }
                Ok(Kept {
                    seq: id,
                    claim: serde_json::from_value(r.get(1)).map_err(unsure)?,
                    replaced_by: r.get::<_, Option<i64>>(2).map(seq).transpose()?,
                    repeats: r
                        .get::<_, Vec<i64>>(4)
                        .into_iter()
                        .map(seq)
                        .collect::<Result<_, _>>()?,
                    undecided: r
                        .get::<_, Vec<i64>>(3)
                        .into_iter()
                        .map(seq)
                        .collect::<Result<_, _>>()?,
                })
            })
            .collect::<Result<Vec<_>, Unsure>>()?;
        if versions {
            Kept::order_versions(&mut kept, edges);
        }
        Ok(kept)
    }

    pub(super) async fn context(
        &self,
        owner: &Owner,
        of: &[Ref],
        around: usize,
    ) -> Result<Vec<Said>, Unsure> {
        let refs: Vec<_> = of.iter().map(|r| json!(r)).collect();
        let count = i64::try_from(around).unwrap_or(i64::MAX);
        let rows = self
            .rows(
                include_str!("lines.sql"),
                &[&self.key(owner), &refs, &count],
            )
            .await?;
        rows.iter()
            .map(|row| {
                let mut b: Value = row.get(0);
                let field = |k: &str| unsure(format!("invalid stored line field {k}"));
                let of = if let Some(origin) = b.get_mut("of") {
                    let source: Ref =
                        serde_json::from_value(origin["source"].take()).map_err(unsure)?;
                    Some(match origin["kind"].as_str() {
                        Some("copy") => Of::Copy((&source).into()),
                        Some("relay") => Of::Relay((&source).into()),
                        _ => return Err(field("of")),
                    })
                } else {
                    None
                };
                let line = Said {
                    of,
                    utc_offset_min: serde_json::from_value(b["utc_offset_min"].take())
                        .map_err(unsure)?,
                    source: serde_json::from_value(b["source"].take()).map_err(unsure)?,
                    place: b["place"].as_u64().ok_or_else(|| field("place"))?,
                    session: serde_json::from_value(b["session"].take()).map_err(unsure)?,
                    speaker: serde_json::from_value(b["speaker"].take()).map_err(unsure)?,
                    person: b["person"] == true,
                    other: b["other"] == true,
                    at: serde_json::from_value(b["at"].take()).map_err(unsure)?,
                    text: serde_json::from_value(b["text"].take()).map_err(unsure)?,
                };
                if let Some(quotes) = row.get::<_, Option<Value>>(1) {
                    let quotes: Vec<psys_cognition::mind::claim::Quote> =
                        serde_json::from_value(quotes).map_err(unsure)?;
                    Ok(line.quoted(&quotes))
                } else {
                    Ok(Some(line))
                }
            })
            .collect::<Result<Vec<_>, Unsure>>()
            .map(|lines| lines.into_iter().flatten().collect())
    }
}
