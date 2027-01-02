// SPDX-License-Identifier: AGPL-3.0-only
//! What both engines need to find and ask for their next step.
use psys_outlets::{commit::RecordReader, run::WorkerError};
use psys_types::{
    CallKind, Json, Lane, Limits, Owner, Private, Record, Shape, SourceRef, StepKey, Unsure,
    Urgency,
};
use std::collections::HashSet;

const PAGE: usize = 256;

pub(crate) fn failed(error: Unsure) -> WorkerError {
    WorkerError(error.0)
}

/// Finished steps, and the number the seat compares with `Step::seen`.
pub(crate) async fn done(
    seat: &dyn RecordReader,
    engine: &str,
    owner: &Owner,
) -> Result<(u64, HashSet<StepKey>), WorkerError> {
    let (mut seen, mut keys) = (0, HashSet::new());
    loop {
        let page = seat.done(engine, owner, seen, PAGE).await.map_err(failed)?;
        let Some((last, _)) = page.last() else {
            return Ok((seen, keys));
        };
        seen = *last;
        keys.extend(page.into_iter().map(|(_, key)| key));
    }
}

/// Every standing record, oldest first.
pub(crate) async fn records(
    seat: &dyn RecordReader,
    engine: &str,
    owner: &Owner,
) -> Result<Vec<Record>, Unsure> {
    let mut found: Vec<Record> = Vec::new();
    loop {
        let after = found.last().map_or(0, |record| record.seq);
        let page = seat.read(engine, owner, after, PAGE).await?;
        if page.is_empty() {
            return Ok(found);
        }
        found.extend(page);
    }
}

/// The seat names each record itself, always at revision one.
pub(crate) fn record_source(record: &Record) -> SourceRef {
    SourceRef {
        id: format!("record:{}", record.seq),
        revision: 1,
    }
}

pub(crate) fn ask(
    (engine, call): (&str, CallKind),
    owner: &Owner,
    model: &str,
    instructions: &str,
    schema: serde_json::Value,
    input: String,
) -> Private {
    Private {
        looks: vec![],
        files: vec![],
        owner: owner.clone(),
        label: engine.into(),
        lane: Lane(engine.into()),
        call: Some(call),
        model: model.into(),
        effort: "low".into(),
        thinking: None,
        max_output: None,
        attempt_ms: None,
        instructions: instructions.into(),
        input,
        shape: Shape {
            name: engine.into(),
            schema: Json(schema.to_string()),
            tries: 2,
        },
        urgency: Urgency::Work,
        limits: Limits {
            turns: 2,
            retries: 1,
            deaths: 1,
            all_deaths: 1,
            ms: 20_000,
        },
    }
}
