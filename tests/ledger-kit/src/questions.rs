// SPDX-License-Identifier: MIT
use crate::{
    Result, error,
    input::{Fixture, moment, record, seq, source},
    owner,
};
use psyche_cognition::mind::{
    claim::{Kind, Moment, Span, Standing, Verdict},
    concept, period,
    ports::{Hit, Inspection, Item, Kept, Scope, View, Walk},
    reading, recall,
};
use psyche_outlets::Owner;
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::Path,
};

fn ids(hits: Vec<Hit>) -> Vec<u64> {
    hits.into_iter()
        .filter_map(|h| match h.item {
            Item::Claim(n) => Some(n),
            Item::Said(_) => None,
        })
        .collect()
}
fn day(p: &Value, k: &str) -> Result<Moment> {
    Ok(moment(p[k].as_i64().ok_or("day")?))
}
fn text<'a>(p: &'a Value, k: &str) -> Result<&'a str> {
    p[k].as_str().ok_or_else(|| "text".into())
}

struct Search<'a> {
    view: &'a dyn View,
    owner: Owner,
    f: &'a Fixture,
    rows: Vec<Kept>,
    decisions: Vec<Verdict>,
    now: Moment,
    limit: usize,
    inspect: Inspection,
}

impl<'a> Search<'a> {
    async fn new(view: &'a dyn View, owner: Owner, f: &'a Fixture, now: Moment) -> Result<Self> {
        let mut keys = vec![];
        for g in f.groups.iter().filter(|g| g.step.owner == owner) {
            keys.extend(g.first..=g.last());
        }
        let inspect = Inspection {
            fiction: false,
            minimum: view.mark(&owner).await.map_err(error)?,
            known_by: None,
            limit: keys.len().saturating_mul(keys.len()),
        };
        let rows = view.claims(&owner, &keys).await.map_err(error)?;
        let decisions = view
            .verdicts(&owner, &keys)
            .await
            .map_err(error)?
            .into_iter()
            .map(|(_, v)| v)
            .collect();
        Ok(Self {
            view,
            owner,
            f,
            rows,
            decisions,
            now,
            limit: keys.len(),
            inspect,
        })
    }
    fn original(&self, n: u64) -> Result<u64> {
        self.f
            .ids
            .get(&n)
            .copied()
            .ok_or_else(|| format!("unexpected result sequence {n}").into())
    }
    async fn about(&self, s: &str, scope: Scope) -> Result<Vec<Kept>> {
        let hits = self
            .view
            .by_links(&self.owner, &[], &[s.to_owned()], scope, self.limit)
            .await
            .map_err(error)?;
        Ok(self
            .view
            .claims(&self.owner, &ids(hits))
            .await
            .map_err(error)?)
    }
    async fn objects(
        &self,
        s: &str,
        pred: &str,
        at: Option<Moment>,
        known: Option<Moment>,
    ) -> Result<BTreeSet<u64>> {
        let rows = if at.is_some() {
            period::timeline(&self.rows, &self.decisions, s, pred, known)
        } else {
            self.about(s, Scope::default()).await?
        };
        let t = at.unwrap_or(self.now);
        Ok(rows
            .iter()
            .filter(|r| r.claim.kind == Kind::Fact)
            .filter(|r| {
                r.claim.held.from.is_none_or(|x| x <= t) && r.claim.held.to.is_none_or(|x| x > t)
            })
            .filter_map(|r| r.claim.relation.as_ref())
            .filter(|r| r.subject == s && r.predicate == pred)
            .map(|r| r.object.parse())
            .collect::<std::result::Result<_, _>>()?)
    }
    async fn fusion(&self, p: &Value) -> Result<Value> {
        let v = usize::try_from(p["v"].as_u64().ok_or("probe")?)?;
        let seeds = ids(self
            .view
            .by_meaning(&self.owner, &self.f.probes[v], Scope::default(), 20)
            .await
            .map_err(error)?);
        let shared = self
            .view
            .shared(&self.owner, &seeds, self.inspect)
            .await
            .map_err(error)?;
        let mut graph = vec![];
        let mut raw = vec![];
        let mut hierarchy = vec![];
        let entities = |n| -> Result<BTreeSet<&str>> {
            let row = self
                .rows
                .iter()
                .find(|r| r.seq == n)
                .ok_or("shared claim outside public snapshot")?;
            if let Some(link) = &row.claim.relation {
                Ok(BTreeSet::from([
                    link.subject.as_str(),
                    link.object.as_str(),
                ]))
            } else {
                Ok(row
                    .claim
                    .about
                    .iter()
                    .map(String::as_str)
                    .filter(|name| !name.starts_with("concept:"))
                    .collect())
            }
        };
        let seed_names = seeds
            .iter()
            .copied()
            .map(entities)
            .collect::<Result<Vec<_>>>()?;
        for (n, count) in shared {
            // A topic in about can also match an imported hierarchy edge.
            // Only h claim rows have a place in either fixture ranking.
            if !self.f.ids.contains_key(&n)
                && self.rows.iter().any(|r| {
                    r.seq == n
                        && r.claim.relation.as_ref().is_some_and(|link| {
                            link.predicate == "kind_of"
                                && link.subject.starts_with("concept:")
                                && link.object.starts_with("concept:")
                        })
                })
            {
                hierarchy.push((n, count));
                continue;
            }
            raw.push((self.original(n)?, count));
            // Only remove votes attributable to concept tags. Never introduce
            // a candidate or increase a count the public operation supplied.
            let names = entities(n)?;
            let votes = seed_names.iter().filter(|s| !s.is_disjoint(&names)).count();
            let translated = count.min(votes);
            if translated > 0 {
                graph.push((Reverse(translated), self.original(n)?));
            }
        }
        graph.sort_unstable();
        let semantic = seeds
            .into_iter()
            .map(|n| self.original(n))
            .collect::<Result<Vec<_>>>()?;
        println!(
            "SHARED {}",
            json!({"probe":v,"seeds":semantic,"counts":raw,"hierarchy":hierarchy})
        );
        let links = graph.into_iter().take(20).map(|(_, id)| id).collect();
        let mut scores = BTreeMap::new();
        for list in [semantic, links] {
            for (rank, id) in (1_u32..).zip(list) {
                *scores.entry(id).or_insert(0.0_f64) += 1.0 / f64::from(60 + rank);
            }
        }
        let mut ranked: Vec<_> = scores.into_iter().collect();
        ranked.sort_by(|(a, x), (b, y)| y.total_cmp(x).then(a.cmp(b)));
        Ok(json!(
            ranked
                .into_iter()
                .take(10)
                .map(|(id, _)| id)
                .collect::<Vec<_>>()
        ))
    }
    async fn answer(&self, q: usize, p: &Value) -> Result<Value> {
        let s = p["subj"].to_string();
        let mut out = vec![];
        match q {
            1..=3 => {
                let at = if q == 1 { None } else { Some(day(p, "at")?) };
                let known = if q == 3 { Some(day(p, "known")?) } else { None };
                return Ok(json!(self.objects(&s, text(p, "pred")?, at, known).await?));
            }
            4 => {
                let pred = text(p, "pred")?;
                let mut history: Vec<_> = self
                    .rows
                    .iter()
                    .filter(|r| {
                        r.claim.kind == Kind::Fact
                            && r.claim
                                .relation
                                .as_ref()
                                .is_some_and(|l| l.subject == s && l.predicate == pred)
                    })
                    .collect();
                history.sort_by_key(|r| (r.claim.held.from, r.seq));
                for r in history {
                    out.push(self.original(r.seq)?);
                }
            }
            5 => {
                let range = day(p, "t1")?..day(p, "t2")?;
                for v in &self.decisions {
                    if matches!(v.standing, Standing::Replaces(_)) && range.contains(&v.learned_at)
                    {
                        out.push(self.original(seq(&v.later)?)?);
                    }
                }
                for r in &self.rows {
                    if r.claim.replaces.is_some() && range.contains(&r.claim.learned_at) {
                        out.push(self.original(r.seq)?);
                    }
                }
            }
            6 | 9 => {
                let at = if q == 9 { Some(day(p, "at")?) } else { None };
                let mut found = BTreeSet::new();
                for mid in self.objects(&s, text(p, "p1")?, at, None).await? {
                    found.extend(
                        self.objects(&mid.to_string(), text(p, "p2")?, at, None)
                            .await?,
                    );
                }
                return Ok(json!(found));
            }
            7 | 8 | 21 => {
                let (e, a, b, place) = (
                    p["e"].to_string(),
                    p["a"].to_string(),
                    p["b"].to_string(),
                    p["place"].to_string(),
                );
                let (walk, at, steps) = match q {
                    7 => (
                        Walk::Near(&e),
                        self.now,
                        u8::try_from(p["k"].as_u64().ok_or("depth")?)?,
                    ),
                    8 => (Walk::Path(&a, &b), self.now, 5),
                    _ => (Walk::Inside(&place, "part_of"), day(p, "at")?, u8::MAX),
                };
                let distances = self
                    .view
                    .walk(&self.owner, walk, at, steps, self.inspect)
                    .await
                    .map_err(error)?;
                if q == 8 {
                    return Ok(json!(distances.first().map(|(_, d)| d)));
                }
                let mut pairs = vec![];
                for (name, d) in distances {
                    pairs.push((name.parse::<u64>()?, d));
                }
                pairs.sort_unstable();
                if q == 7 {
                    return Ok(json!(pairs));
                }
                out.extend(pairs.into_iter().map(|(n, _)| n));
            }
            10 | 11 => {
                let id = p["claim"].as_u64().ok_or("claim")?;
                let (_, n) = self.f.target(id)?;
                let result = recall::roots(self.view, &self.owner, n)
                    .await
                    .map_err(error)?;
                println!(
                    "ROOTS {}",
                    json!({"q":q,"claim":id,"record":n,"roots":result.roots,"unknown":result.unknown})
                );
                if q == 11 {
                    return Ok(json!(result.roots.len()));
                }
                for r in result.sources {
                    out.push(
                        r.id.strip_prefix("source:")
                            .ok_or("unexpected source")?
                            .parse::<u64>()?,
                    );
                }
            }
            12 | 13 => {
                let line = source(p["source"].as_u64().ok_or("source")?);
                let impact = self
                    .view
                    .preview(&self.owner, &line, self.inspect)
                    .await
                    .map_err(error)?;
                let redraw: BTreeSet<_> = impact.redraw.into_iter().collect();
                if q == 12 {
                    let affected = self
                        .view
                        .claims(&self.owner, &impact.fall)
                        .await
                        .map_err(error)?;
                    assert_eq!(affected.len(), impact.fall.len());
                    // h requires every parent. Start with all standing claims
                    // and remove unsupported records until no more can fall.
                    let mut standing: BTreeSet<_> =
                        self.rows.iter().map(|r| record(r.seq)).collect();
                    loop {
                        let before = standing.len();
                        for r in &affected {
                            let c = &r.claim;
                            let cited = c.evidence.is_empty()
                                || c.evidence.iter().any(|q| q.line.id != line.id);
                            if !cited
                                || !c
                                    .derived_from
                                    .iter()
                                    .all(|parent| standing.contains(parent))
                            {
                                standing.remove(&record(r.seq));
                            }
                        }
                        if standing.len() == before {
                            break;
                        }
                    }
                    let mut fall_ids = vec![];
                    let mut redraw_ids = vec![];
                    for n in impact.fall {
                        let id = self.original(n)?;
                        fall_ids.push(id);
                        if redraw.contains(&n) {
                            redraw_ids.push(id);
                        }
                        if !standing.contains(&record(n)) {
                            out.push(id);
                        }
                    }
                    fall_ids.sort_unstable();
                    redraw_ids.sort_unstable();
                    println!(
                        "PREVIEW {}",
                        json!({"source":p["source"],"fall":fall_ids,"redraw":redraw_ids})
                    );
                    out.sort_unstable();
                    fall_ids.retain(|id| redraw_ids.binary_search(id).is_err());
                    return Ok(json!({"product":fall_ids,"translated":out}));
                } else {
                    for r in &self.rows {
                        if redraw.contains(&r.seq)
                            && r.claim.evidence.iter().any(|q| q.line == line)
                        {
                            out.push(self.original(r.seq)?);
                        }
                    }
                }
            }
            14 => {
                let seed = format!("concept:{}", p["concept"]);
                let mut names = concept::below(&self.rows, &seed, text(p, "holder")?, self.now);
                names.insert(seed);
                for r in &self.rows {
                    if r.replaced_by.is_none() && r.claim.about.iter().any(|n| names.contains(n)) {
                        out.push(self.original(r.seq)?);
                    }
                }
            }
            15 => {
                let history = reading::history(&self.rows, text(p, "holder")?, &s);
                let mut rows = history.present;
                rows.extend(history.earlier);
                rows.sort_by_key(|r| (r.claim.learned_at, r.seq));
                for r in rows {
                    out.push(self.original(r.seq)?);
                }
            }
            16 => {
                return Ok(json!(
                    self.view
                        .differences(&self.owner, &s, self.inspect)
                        .await
                        .map_err(error)?
                ));
            }
            17 => {
                let pairs = self
                    .view
                    .overlaps(&self.owner, &["works_at", "lives_in"], self.inspect)
                    .await
                    .map_err(error)?;
                let mut mapped = vec![];
                for (a, b) in pairs {
                    let (a, b) = (self.original(a)?, self.original(b)?);
                    mapped.push((a.min(b), a.max(b)));
                }
                mapped.sort_unstable();
                return Ok(json!(mapped));
            }
            18 => {
                let starts = day(p, "t1")?..day(p, "t2")?;
                let span = Span {
                    from: Some(starts.start),
                    to: Some(starts.end),
                };
                let scope = Scope {
                    within: Some(span),
                    ..Scope::default()
                };
                let hits = self
                    .view
                    .by_time(&self.owner, span, scope, self.limit)
                    .await
                    .map_err(error)?;
                let e = p["e"].to_string();
                let mut events = self
                    .view
                    .claims(&self.owner, &ids(hits))
                    .await
                    .map_err(error)?;
                events.retain(|r| {
                    r.claim.kind == Kind::Event
                        && r.claim.held.from.is_some_and(|t| starts.contains(&t))
                        && r.claim
                            .relation
                            .as_ref()
                            .is_some_and(|l| l.subject == e || l.object == e)
                });
                events.sort_by_key(|r| (r.claim.held.from, r.seq));
                for r in events {
                    out.push(self.original(r.seq)?);
                }
            }
            19 => {
                let v = usize::try_from(p["v"].as_u64().ok_or("probe")?)?;
                let hits = self
                    .view
                    .by_meaning(&self.owner, &self.f.probes[v], Scope::default(), 10)
                    .await
                    .map_err(error)?;
                for n in ids(hits) {
                    out.push(self.original(n)?);
                }
            }
            20 => return self.fusion(p).await,
            22 => {
                let words = |key| {
                    self.view
                        .by_words(&self.owner, key, Scope::default(), self.limit)
                };
                let first: BTreeSet<_> = ids(words(text(p, "w1")?).await.map_err(error)?)
                    .into_iter()
                    .collect();
                for n in ids(words(text(p, "w2")?).await.map_err(error)?) {
                    if first.contains(&n)
                        && let Some(id) = self.f.ids.get(&n)
                    {
                        out.push(*id);
                    }
                }
            }
            _ => return Err("unclassified query".into()),
        }
        // Entity sets in Q1–3, Q6 and Q9 are already ordered. Only unordered
        // claim lists need sorting after mapping journal numbers to fixture IDs.
        if matches!(q, 5 | 10 | 13 | 14 | 22) {
            out.sort_unstable();
        }
        Ok(json!(out))
    }
}

pub async fn before(view: &dyn View, f: &Fixture, data: &Path) -> Result<()> {
    let params: Value = serde_json::from_slice(&fs::read(data.join("params.json"))?)?;
    for (q, indices) in [(5, [0, 32, 36, 57]), (10, [12, 16, 33, 57])] {
        let name = format!("Q{q}");
        for i in indices {
            let p = &params[&name][i];
            let who = if q == 5 {
                owner(text(p, "owner")?)?
            } else {
                f.target(p["claim"].as_u64().ok_or("claim")?)?.0.clone()
            };
            let search = Search::new(view, who, f, day(&params, "now")?).await?;
            let actual = search.answer(q, p).await?;
            println!("BEFORE {}", json!({"q":name,"i":i,"actual":actual}));
        }
    }
    Ok(())
}

pub async fn score(view: &dyn View, f: &Fixture, data: &Path) -> Result<()> {
    let params: Value = serde_json::from_slice(&fs::read(data.join("params.json"))?)?;
    let setup = std::time::Instant::now();
    let mut searches = vec![];
    for o in f.owners() {
        searches.push(Search::new(view, o, f, day(&params, "now")?).await?);
    }
    println!("TIME setup {}", setup.elapsed().as_micros());
    let mut results = json!({});
    let mut product = vec![];
    for q in 1..=22 {
        let name = format!("Q{q}");
        let cases = params[&name].as_array().ok_or("cases")?;
        let mut answers = vec![];
        for p in cases {
            let o = if let Some(id) = p["source"].as_u64() {
                owner(f.source_owners.get(&id).ok_or("unknown source")?)?
            } else if matches!(q, 10 | 11) {
                f.target(p["claim"].as_u64().ok_or("claim")?)?.0.clone()
            } else {
                owner(text(p, "owner")?)?
            };
            let search = searches
                .iter()
                .find(|s| s.owner == o)
                .ok_or("missing owner")?;
            let started = std::time::Instant::now();
            let mut answer = search.answer(q, p).await?;
            if q == 12 {
                product.push(answer["product"].take());
                answer = answer["translated"].take();
            }
            answers.push(answer);
            println!(
                "QUERY {name} {} {}",
                answers.len() - 1,
                started.elapsed().as_nanos()
            );
        }
        results[&name] = json!({"gap":null,"total":cases.len(),"answers":answers});
    }
    // The oracle is not available to the adapter while answering.
    let oracle: Value = serde_json::from_slice(&fs::read(data.join("answers.json"))?)?;
    for q in 1..=22 {
        let name = format!("Q{q}");
        let expected = oracle[&name].as_array().ok_or("oracle")?;
        assert_eq!(results[&name]["total"], expected.len());
        let answered = results[&name]["answers"].as_array().ok_or("answers")?;
        let wrong: Vec<_> = answered
            .iter()
            .enumerate()
            .filter(|(i, a)| **a != expected[*i])
            .map(
                |(i, a)| json!({"i":i,"params":params[&name][i],"expected":expected[i],"actual":a}),
            )
            .collect();
        let correct = answered.len() - wrong.len();
        if q == 12 {
            assert_eq!(product.len(), expected.len());
            let raw = product.iter().zip(expected).filter(|(a, b)| a == b).count();
            println!(
                "SCORE Q12 product={raw}/{} translated={correct}/{}",
                expected.len(),
                expected.len()
            );
            results[&name]["product"] = json!({"answers":product,"correct":raw});
        } else {
            println!("SCORE {name} {correct}/{} gap=None", expected.len());
        }
        results[&name]["correct"] = json!(correct);
        results[&name]["wrong"] = json!(wrong);
    }
    fs::write(env::var("RESULT")?, serde_json::to_vec_pretty(&results)?)?;
    Ok(())
}
