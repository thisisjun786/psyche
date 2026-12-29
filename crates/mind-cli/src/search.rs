// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    Client, Ledger, Query,
    embedding::Measured,
    index::{self, Models},
    seat::Seat,
};
use anyhow::{Context, Result, anyhow, ensure};
use psyche_cognition::mind::{
    claim::{Moment, Quote},
    engine::Engine,
    ports::{Embed, Item, Judge, Use, View},
    recall::{self, Status},
};
use psyche_outlets::{
    At,
    outlets::{Cx, Note, Opening, OpeningIn, Outlet},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};

fn status(s: &Status) -> &'static str {
    match s {
        Status::Complete => "complete",
        Status::Late => "late",
        Status::Failed(_) => "failed",
    }
}

async fn opening(
    seat: &Arc<Seat>,
    engine: &Engine,
    now: Moment,
    limit: usize,
) -> Result<(Vec<Note>, String, Vec<Quote>)> {
    let input = OpeningIn {
        owner: seat.owner.clone(),
        session: "cli".into(),
    };
    let cx = Cx {
        utc_offset_min: None,
        now: At(0),
        deadline: At(Opening::LIMIT_MS),
        cancel: Default::default(),
    };
    let mut best = (vec![], String::new(), vec![]);
    let (mut low, mut high) = (1, Engine::OPENING_CHARS);
    let mut chars = high;
    // Try the unchanged opening first. Each retry halves the remaining
    // character interval, but only the serialized token count decides fit.
    for _ in 0..(2 + Engine::OPENING_CHARS.ilog2()) {
        let notes = engine
            .opening_at(&input, &cx, chars, now)
            .await
            .map_err(|_| anyhow!("opening failed"))?;
        let size = notes.iter().map(|n| n.text.chars().count()).sum::<usize>();
        let candidate = retain(notes, limit)?;
        if size > 0 && candidate.0.is_empty() {
            high = size - 1;
        } else {
            if !candidate.0.is_empty() {
                best = candidate;
            }
            low = chars + 1;
        }
        if low > high {
            break;
        }
        // Opening publishes the ranges it returns. A discarded trial must
        // not hide standing requests from the next selection.
        engine.restore(&input.owner, &input.session, &[]);
        chars = low.midpoint(high);
    }
    Ok(best)
}

// Everything but the cancel handle is a plain copy.
fn again<'a>(query: &recall::Query<'a>) -> recall::Query<'a> {
    recall::Query {
        cancel: query.cancel.clone(),
        ..*query
    }
}

/// With `compare`, the model may settle one pair of conflicting statements
/// among the results. The search is then repeated with its verdict.
pub async fn search(
    mut ledger: Ledger,
    q: &Query,
    models: Models,
    compare: Option<&Client>,
) -> Result<(Value, Arc<Seat>)> {
    ensure!(!q.question.trim().is_empty(), "empty question");
    let start = Instant::now();
    let embed = models.embed()?;
    let judge = models.judge()?;
    let load_ms = start.elapsed().as_millis();
    let project = Instant::now();
    let view: Arc<dyn View> = index::view(embed.as_ref()).await?.into();
    let owner = index::project(&mut ledger, embed.as_ref(), view.as_ref()).await?;
    let seat = Arc::new(Seat::new(ledger)?);
    let project_ms = project.elapsed().as_millis();
    let search = Instant::now();
    let now = q.now.unwrap_or_else(|| chrono::Utc::now().fixed_offset());
    let mut query = recall::Query::new(&owner, &q.question, Moment(now.timestamp_millis()));
    if let Some(ms) = q.recall_ms {
        query.timeout = Duration::from_millis(ms);
    }
    let question = Measured::new(embed);
    let vectors = question
        .embed(std::slice::from_ref(&q.question), Use::Asked, &query.cancel)
        .await;
    let (late, failed) = question.counts();
    if let Ok(rows) = &vectors
        && failed == 0
    {
        query.vector = &rows[0];
    }
    query.judge = judge.as_ref().map(|j| j as &dyn Judge);
    let embed_ms = search.elapsed().as_millis();
    let limit = usize::try_from(q.tokens)?;
    query.seat = Some(seat.as_ref());
    let mut out = memories(&seat, view.clone(), again(&query), limit).await?;
    let pair = serde_json::from_value::<Option<(u64, u64)>>(out["contested"].clone())?;
    if let (Some(client), Some(pair)) = (compare, pair) {
        let engine = seat.engine(view.clone(), client.model().into());
        // Any failure here leaves a complete answer to the question.
        if matches!(
            crate::drive::compare(&seat, &engine, client, pair).await,
            Ok(true)
        ) {
            out = memories(&seat, view, query, limit).await?;
        }
        out["compare_calls"] = client.report();
    }
    out["now"] = json!(now.to_rfc3339());
    out["load_ms"] = json!(load_ms);
    out["project_ms"] = json!(project_ms);
    out["embed_ms"] = json!(embed_ms);
    out["embed_late"] = json!(late);
    out["embed_failed"] = json!(failed);
    out["search_ms"] = json!(search.elapsed().as_millis());
    Ok((out, seat))
}

async fn memories(
    seat: &Arc<Seat>,
    view: Arc<dyn View>,
    query: recall::Query<'_>,
    limit: usize,
) -> Result<Value> {
    let encoder = tiktoken_rs::o200k_base_singleton();
    let recall_start = Instant::now();
    let engine = seat.engine(view, String::new());
    let (notes, first, mut given) = opening(seat, &engine, query.now, limit).await?;
    let view = engine
        .recall_view(&seat.owner)
        .await
        .map_err(|e| anyhow!(e.0))?;
    let mut query = recall::Query {
        given: &given,
        ..query
    };
    let first_tokens = encoder.count_ordinary(&first);
    let remaining = limit - first_tokens;
    query.chars = remaining.saturating_mul(5);
    // Heard uses this same recall function. Its plug discards the ranking
    // and cannot accept a smaller character budget or a longer deadline.
    let (ranked, text, tokens) = loop {
        let result = recall::recall(view.as_ref(), &query)
            .await
            .map_err(|_| anyhow!("recall failed"))?;
        let heard = result.note.as_ref().map_or("", |note| note.text.as_str());
        let text = join(&first, heard);
        let tokens = encoder.count_ordinary(&text);
        if tokens <= limit {
            break (result, text, tokens);
        }
        query.chars = heard.chars().count().saturating_mul(remaining) / (tokens - first_tokens);
    };
    let recall_ms = recall_start.elapsed().as_millis();
    let mut roots = BTreeMap::<String, BTreeSet<String>>::new();
    let mut data = BTreeMap::new();
    let ledger = seat.lock().map_err(|_| anyhow!("ledger unavailable"))?;
    for (line, _) in ledger.lines()? {
        let speaker = (!line.speaker.is_empty()).then_some(line.speaker);
        let id = line.source.id;
        data.insert(
            id.clone(),
            json!({"text":line.text,"speaker":speaker,"session":line.session,"at":line.at}),
        );
        roots.insert(id.clone(), BTreeSet::from([id]));
    }
    for (seq, record) in ledger.records()? {
        let mut ids = BTreeSet::new();
        let id = format!("record:{seq}");
        let bases = match record {
            crate::ledger::Record::Claim(claim) => {
                data.insert(id.clone(), json!(claim));
                claim.rests_on()
            }
            crate::ledger::Record::Verdict(v) => v.rests_on(),
        };
        for source in bases {
            ids.extend(
                roots
                    .get(&source.id)
                    .context("unavailable evidence")?
                    .iter()
                    .cloned(),
            );
        }
        roots.insert(id, ids);
    }
    let mut items = vec![];
    for hit in &ranked.ranking.hits {
        let id = match &hit.item {
            Item::Claim(seq) => format!("record:{seq}"),
            Item::Said(line) => line.id.clone(),
        };
        let mut contributions = json!({});
        for (path, rank) in &hit.ranks {
            contributions[format!("{path:?}").to_lowercase()] =
                json!({"rank":rank,"score":recall::Ranked::contribution(*rank)});
        }
        items.push(json!({"id":id,"item":data.get(&id).context("stale view item")?,
            "source_ids":roots[&id],"score":hit.score,"contributions":contributions,"judged":hit.judged}));
    }
    let mut paths = json!({});
    for (path, s) in &ranked.ranking.paths {
        paths[format!("{path:?}").to_lowercase()] = json!(status(s));
    }
    let mut sources = BTreeSet::<&String>::new();
    for note in notes.iter().chain(&ranked.note) {
        for source in &note.from {
            sources.extend(roots.get(&source.id).context("withdrawn evidence")?);
        }
    }
    drop(ledger);
    let heard = ranked.note.as_ref().map_or("", |note| note.text.as_str());
    given.extend(ranked.delivered);
    Ok(json!({"text":text,"items":items,"source_ids":sources,
        "opening":first,"opening_tokens":first_tokens,"heard":heard,"heard_tokens":encoder.count_ordinary(heard),
        "paths":paths,"judge":ranked.ranking.judge.as_ref().map(status),"delivered":given,
        "contested":ranked.contested,"memory_tokens":tokens,"recall_ms":recall_ms}))
}

fn join(first: &str, heard: &str) -> String {
    match (first, heard) {
        ("", text) | (text, "") => text.to_owned(),
        _ => format!("{first}\n{heard}"),
    }
}

// Accept the engine's selection intact, including its provenance.
fn retain(notes: Vec<Note>, limit: usize) -> Result<(Vec<Note>, String, Vec<Quote>)> {
    let first = notes
        .iter()
        .map(|n| n.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if tiktoken_rs::o200k_base_singleton().count_ordinary(&first) > limit / 4 {
        return Ok((vec![], String::new(), vec![]));
    }
    let mut given = Vec::new();
    for note in &notes {
        let body: Value = serde_json::from_str(&note.text)?;
        let ranges: Vec<(usize, u32, u32)> = serde_json::from_value(body["moirai_ranges"].clone())?;
        for (index, start, end) in ranges {
            let source = note.from.get(index).context("invalid opening source")?;
            given.push(Quote {
                line: source.into(),
                start,
                end,
            });
        }
    }
    Ok((notes, first, given))
}

#[cfg(test)]
mod tests;

#[tokio::test]
async fn search_shows_the_same_pending_pair_as_heard() -> Result<()> {
    use psyche_cognition::mind::{
        claim::{Claim, Kind, Span},
        recall::MemoryView,
    };
    // A saved space at the boundary after redraw and before comparison.
    let dir = tempfile::tempdir()?;
    let mut ledger = Ledger::open(dir.path(), "pending")?;
    let mut input = String::new();
    for (id, text) in [("kept", "Oslo"), ("edit", "Seoul")] {
        input.push_str(&format!(
            "{}\n",
            json!({"session":"s","id":id,"speaker":"Ada","at":"2025-01-01T00:00:00Z","text":text})
        ));
    }
    ledger.stage(input.as_bytes())?;
    let tx = ledger.db.transaction()?;
    tx.execute_batch(r#"
        INSERT INTO entries(seq) VALUES(2),(3),(4),(5),(6),(7),(8);
        INSERT INTO fallen(id) VALUES('removed'),('record:2'),('record:5');
        INSERT INTO worker_done VALUES('form/1/s/1/0',3,2),('edit',4,1),
            ('correct/1/1/edit',6,2),('form/1/s/2/again/3/0',8,2);
        INSERT INTO worker_records VALUES
            (3,3,'mind_left_out',0,'[]','{"ids":[{"id":"kept","revision":1},{"id":"removed","revision":1}]}'),
            (4,4,'mind_claim',0,'[]',NULL),
            (6,6,'mind_link',0,'[]','{"earlier":2,"later":4,"reason":"corrected","joint":{"coverage":3,"positions":[0,1]}}'),
            (7,8,'mind_claim',0,'[]',NULL),(8,8,'mind_left_out',0,'[]','{"ids":[{"id":"kept","revision":1}]}');
    "#)?;
    for (seq, id, text) in [(4, "edit", "Seoul"), (7, "kept", "Oslo")] {
        let claim = Claim {
            confidence: None,
            visibility: Default::default(),
            layer: Default::default(),
            revision_state: None,
            kind: Kind::Fact,
            holder: "Ada".into(),
            origin: None,
            text: text.into(),
            relation: None,
            about: vec![],
            held: Span::default(),
            said_at: None,
            utc_offset_min: None,
            held_utc_offset_min: None,
            learned_at: Moment(1),
            fiction: false,
            always: false,
            evidence: vec![Quote {
                line: crate::ledger::reference(id.into()),
                start: 0,
                end: text.len().try_into()?,
            }],
            derived_from: vec![],
            replaces: None,
        };
        tx.execute(
            "UPDATE entries SET body=?1 WHERE seq=?2",
            rusqlite::params![serde_json::to_string(&claim)?, seq],
        )?;
    }
    tx.commit()?;
    let seat = Arc::new(Seat::new(ledger)?);
    let mut query = recall::Query::new(&seat.owner, "Oslo", Moment(10));
    query.seat = Some(seat.as_ref());
    let answer = memories(&seat, Arc::new(MemoryView::default()), query, 2048).await?;
    let heard: Value = serde_json::from_str(answer["heard"].as_str().context("missing note")?)?;
    assert!(
        heard["memory_data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["undecided"]
                .as_array()
                .is_some_and(|pair| pair.len() == 2)),
        "{heard}"
    );
    Ok(())
}
