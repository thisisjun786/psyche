// SPDX-License-Identifier: AGPL-3.0-only
//! What a journal entry may hold. Text is kept as written: automatic masking
//! is off by default (decision 0010).
use crate::{Session, Store, StoreError};
use psys_types::*;
use serde_json::{Value, value::RawValue};

// The whole grammar is checked iteratively, so nesting has no limit. Only
// decoding each string finds a lone surrogate.
fn well_formed(json: &str) -> bool {
    if serde_json::from_str::<&RawValue>(json).is_err() {
        return false;
    }
    let mut rest = json;
    while let Some(start) = rest.find('"') {
        let mut strings = serde_json::Deserializer::from_str(&rest[start..]).into_iter::<String>();
        if !matches!(strings.next(), Some(Ok(_))) {
            return false;
        }
        rest = &rest[start + strings.byte_offset()..];
    }
    true
}

// Call arguments and provider items are JSON held in strings. Reject a
// malformed one before it is stored, since it could never be sent again.
pub(super) fn check(value: &Value, seq: u64) -> Result<(), StoreError> {
    fn entry(value: &Value) -> bool {
        match value {
            Value::Array(items) => items.iter().all(entry),
            Value::Object(map) => map
                .iter()
                .all(|(name, field)| match (name.as_str(), field) {
                    ("raw", Value::String(raw)) => well_formed(raw),
                    ("args", Value::String(args))
                        if map.get("kind").and_then(Value::as_str) == Some("call") =>
                    {
                        well_formed(args)
                    }
                    _ => entry(field),
                }),
            _ => true,
        }
    }
    entry(value)
        .then_some(())
        .ok_or(StoreError::Damaged { seq })
}

impl<S: Store> Session<S> {
    /// Byte lengths before instruction plugs contributed to the opening.
    /// Legacy journals identify only the complete frozen strings.
    pub fn caller_bytes(&self) -> Result<[usize; 2], StoreError> {
        let invalid = StoreError::Damaged { seq: 1 };
        let Some(Entry::Opened(opening)) = self.items()?.first().map(|i| &i.event) else {
            return Err(invalid);
        };
        let first = self.read().first().ok_or_else(|| invalid.clone())?;
        let line: Value = serde_json::from_str(&first.0).map_err(|_| invalid.clone())?;
        match line.get("caller_bytes") {
            Some(value) => serde_json::from_value(value.clone()).map_err(|_| invalid),
            None => Ok([opening.fixed.len(), opening.tail.len()]),
        }
    }
}

/// Reserved journal representation of a blocked call. Never dispatch it,
/// including when restoring a run before its permission decision. A host
/// writes it to stop one call, and malformed arguments become it.
pub const MASKED_ARGUMENTS: &str = r#"{"_psyche_masked":true}"#;

fn block_malformed(args: &mut Json) -> bool {
    if args.0 != MASKED_ARGUMENTS && !well_formed(&args.0) {
        args.0 = MASKED_ARGUMENTS.into();
    }
    args.0 == MASKED_ARGUMENTS
}

/// Return the recordable answer and zero-based indices in `Answer::blocks`
/// of calls the runtime must refuse. Drop the answer on `None`: a provider
/// item is not valid JSON. This never grants permission.
pub fn mask_answer(answer: &Answer) -> Option<(Answer, Vec<usize>)> {
    let mut answer = answer.clone();
    let mut blocked = Vec::new();
    for (index, block) in answer.blocks.iter_mut().enumerate() {
        if let Block::Call { args, .. } = block
            && block_malformed(args)
        {
            blocked.push(index);
        }
    }
    check(&crate::pieces::encode_answer(&answer), 0).ok()?;
    Some((answer, blocked))
}

/// Settle the parts of an entry that the journal itself decides.
pub(super) fn prepare(event: &mut Entry) -> Option<()> {
    match event {
        Entry::Opened(o) => o.tools.sort_by(|a, b| a.name.cmp(&b.name)),
        Entry::PlugFailed { plug, outlet, why } => {
            for (field, fallback) in [
                (plug, "unnamed"),
                (outlet, "unnamed"),
                (why, "no reason given"),
            ] {
                if field.trim().is_empty() {
                    *field = fallback.into();
                }
            }
        }
        Entry::ToolResult {
            text, view, how, ..
        }
        | Entry::LateTool {
            text, view, how, ..
        } => {
            text.push_str(match how {
                How::Cut => "\n[tool stopped]",
                How::Unknown => "\n[tool outcome unknown]",
                How::Done | How::Failed | How::Blocked => "",
            });
            view.start = text.ceil_char_boundary(view.start);
            view.end = text.floor_char_boundary(view.end);
            view.start = view.start.min(view.end);
        }
        _ => {}
    }
    Some(())
}
