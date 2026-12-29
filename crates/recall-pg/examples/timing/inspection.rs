// SPDX-License-Identifier: AGPL-3.0-only
use super::{Result, data, latency};
use psyche_cognition::mind::{
    claim::{Kind, Moment, Ref, Relation, Span},
    ports::{Batch, Inspection, Item, Scope, View, Walk},
};
use std::{collections::BTreeMap, time::Instant};

// A binary tree of places, competing assignments and two holders per site.
pub(super) async fn load(v: &impl View, mixed: bool) -> Result<()> {
    let o = data::owner(0)?;
    for start in (0..200_000).step_by(500) {
        let mut b = Batch::default();
        for n in start + 1..=start + 500 {
            data::Record::new(0, n)?.append(&mut b)?;
            let (_, c, _) = b.claims.last_mut().ok_or("missing claim")?;
            let slot = (n - 1) % 10;
            let site = (n - 1) / 10 + 1;
            c.kind = if slot >= 8 { Kind::Reading } else { Kind::Fact };
            c.held = Span::default();
            if slot >= 8 {
                c.holder = format!("reader{slot}");
            }
            let node = (site - 1) * 6 + slot + 1;
            let (subject, predicate, object) = if slot < 6 {
                (
                    format!("place{node}"),
                    "within",
                    format!("place{}", node / 2),
                )
            } else {
                (
                    format!("site{site}"),
                    "assigned",
                    format!("place{}", site * 2 + slot % 2),
                )
            };
            c.text = format!("{subject} {predicate} {object}");
            c.about = vec![subject.clone(), object.clone()];
            // Keep all names while representing the outer leaves as plain claims.
            c.relation = (!(mixed && slot < 6 && node > 80_000)).then_some(Relation {
                subject,
                predicate: predicate.into(),
                object,
            });
            let (line, vector) = b.said.last_mut().ok_or("missing line")?;
            line.text.clone_from(&c.text);
            c.evidence[0].end = u32::try_from(c.text.len())?;
            vector.clear();
        }
        v.apply(&o, &b).await.map_err(|e| e.0)?;
    }
    Ok(())
}

pub(super) async fn measure(v: &impl View) -> Result<()> {
    let o = data::owner(0)?;
    let minimum = v.mark(&o).await.map_err(|e| e.0)?;
    if minimum.record != 200_000 || minimum.withdrawal != 0 {
        return Err("expected full relation load".into());
    }
    let read = Inspection {
        fiction: false,
        minimum,
        known_by: None,
        limit: 100,
    };
    let mut samples = BTreeMap::new();
    let mut stamp = |name, start: Instant| {
        samples
            .entry(name)
            .or_insert_with(Vec::new)
            .push(start.elapsed())
    };
    let at = Moment(i64::MAX);
    for q in 1..=100 {
        let n = q * 191;
        let ids: Vec<_> = (0..100).map(|i| u64::from(n) + i * 1700).collect();
        let cutoff = data::Record::new(0, 190_000)?.span().from;
        let t = Instant::now();
        let rows = v.claims_at(&o, &ids, cutoff).await.map_err(|e| e.0)?;
        stamp("claims_at", t);
        if !rows.iter().map(|r| r.seq).eq(ids) {
            return Err("unexpected historical rows".into());
        }
        let a = format!("place{n}");
        let b = format!("place{}", n * 4);
        for (name, w, steps) in [
            ("near", Walk::Near(&a), 3),
            ("path", Walk::Path(&a, &b), 5),
            ("inside", Walk::Inside(&a, "within"), 10),
        ] {
            let t = Instant::now();
            let result = v.walk(&o, w, at, steps, read).await.map_err(|e| e.0)?;
            stamp(name, t);
            if result.is_empty() || (name == "path" && result != [(b.clone(), 2)]) {
                return Err("unexpected traversal".into());
            }
        }
        let site = format!("site{n}");
        let t = Instant::now();
        let diff = v.differences(&o, &site, read).await.map_err(|e| e.0)?;
        stamp("differences", t);
        let t = Instant::now();
        let pairs = v.overlaps(&o, &["assigned"], read).await.map_err(|e| e.0)?;
        stamp("overlaps", t);
        if diff.len() != 1 || pairs.len() != 100 {
            return Err("missing comparisons".into());
        }
        let source = Ref {
            id: format!("line-{n}"),
            revision: 1,
        };
        let t = Instant::now();
        let impact = v.preview(&o, &source, read).await.map_err(|e| e.0)?;
        stamp("preview", t);
        if impact.fall != [u64::from(n)] {
            return Err("unexpected impact".into());
        }
        let vector = data::Record::new(0, n)?.query();
        let t = Instant::now();
        let hits = v
            .by_meaning(&o, &vector, Scope::default(), 20)
            .await
            .map_err(|e| e.0)?;
        stamp("meaning", t);
        let seeds: Vec<_> = hits
            .into_iter()
            .filter_map(|h| match h.item {
                Item::Claim(id) => Some(id),
                Item::Said(_) => None,
            })
            .collect();
        let begin = Instant::now();
        let graph = v
            .shared(&o, &seeds, Inspection { limit: 20, ..read })
            .await
            .map_err(|e| e.0)?;
        stamp("shared", begin);
        stamp("meaning_and_shared", t);
        if seeds.len() != 20 || graph.len() != 20 {
            return Err("incomplete lists".into());
        }
    }
    for (name, times) in samples {
        println!("RESULT {name} {}", latency(times));
    }
    Ok(())
}
