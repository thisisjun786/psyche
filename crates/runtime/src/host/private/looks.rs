// SPDX-License-Identifier: AGPL-3.0-only
//! Optional engine reads. No access to the runtime's general tool dispatcher.
use std::{
    collections::{HashMap, HashSet},
    time::SystemTime,
};

use psys_outlets::{
    At,
    commit::Step,
    model::Block,
    outlets::Cx,
    run::{Looks, Private, PrivateEnd},
};

use super::Control;

pub(super) type Schemas = HashMap<String, jsonschema::Validator>;

pub(super) fn tools(
    run: &Private,
    looks: Option<(&Step, &dyn Looks)>,
) -> Result<Schemas, PrivateEnd> {
    if !run.looks.is_empty() && looks.is_none_or(|(step, _)| step.owner != run.owner) {
        return Err(PrivateEnd::Unreadable);
    }
    let mut schemas = Schemas::new();
    for look in &run.looks {
        let schema = serde_json::from_str(&look.schema.0).map_err(|_| PrivateEnd::Unreadable)?;
        let validator = jsonschema::validator_for(&schema).map_err(|_| PrivateEnd::Unreadable)?;
        if look.name.is_empty() || schemas.insert(look.name.clone(), validator).is_some() {
            return Err(PrivateEnd::Unreadable);
        }
    }
    Ok(schemas)
}

pub(super) async fn read(
    looks: Option<(&Step, &dyn Looks)>,
    schemas: &Schemas,
    blocks: &[Block],
    control: &Control<'_>,
) -> Result<Vec<Block>, PrivateEnd> {
    let (step, handler) = looks.ok_or(PrivateEnd::Unreadable)?;
    let mut ids = HashSet::new();
    let mut calls = vec![];
    for block in blocks {
        let Block::Call { id, tool, args, .. } = block else {
            continue;
        };
        let schema = schemas.get(tool).ok_or(PrivateEnd::Unreadable)?;
        let args_value = serde_json::from_str(&args.0).map_err(|_| PrivateEnd::Unreadable)?;
        if id.is_empty() || !ids.insert(id) || !schema.is_valid(&args_value) {
            return Err(PrivateEnd::Unreadable);
        }
        calls.push((id, tool, args));
    }
    if calls.is_empty() {
        return Err(PrivateEnd::Unreadable);
    }
    let mut results = Vec::with_capacity(calls.len());
    for (id, tool, args) in calls {
        if let Some(end) = control.stopped() {
            return Err(end);
        }
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let left = control.limit.saturating_sub(control.started.elapsed());
        let cx = Cx {
            utc_offset_min: psys_session_journal::utc_offset_min(At(now)),
            now: At(now),
            deadline: At(now.saturating_add(left.as_millis() as u64)),
            cancel: control.admission.cancel.clone(),
        };
        let text = handler
            .look(step, tool, args, &cx)
            .await
            .map_err(|_| PrivateEnd::Unreadable)?;
        results.push(Block::Result {
            id: id.clone(),
            text,
            error: false,
        });
    }
    Ok(results)
}
