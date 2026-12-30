// SPDX-License-Identifier: AGPL-3.0-only
use psys_record::{MASKED_ARGUMENTS, mask_received_fields};
use psys_types::Block;
use serde_json::Value;
use std::hash::{BuildHasher, RandomState};
use std::sync::LazyLock;

/// Never serialize the signature or interpolate model-supplied field names.
/// A secret can appear in a key as well as in a value.
#[derive(PartialEq, Eq)]
pub(super) struct MaskedCall {
    signature: u64,
    pub category: &'static str,
}

fn masked(block: &Block) -> bool {
    matches!(block, Block::Call { args, .. } if args.0 == MASKED_ARGUMENTS)
}

/// Count calls, not blocks. Adjacent text can merge later in the stream.
pub(super) fn mask_fields(
    blocks: &mut [Block],
    hidden: &[String],
    refusals: &mut Vec<(usize, MaskedCall)>,
) -> Option<()> {
    let mut offset = 0;
    for block in blocks {
        let Block::Call { args, .. } = &*block else {
            mask_received_fields(std::slice::from_mut(block), hidden)?;
            continue;
        };
        let mut checked = block.clone();
        mask_received_fields(std::slice::from_mut(&mut checked), hidden)?;
        if masked(&checked) {
            let signature = signature(&args.0);
            let category = if args.0 == MASKED_ARGUMENTS {
                "reserved redaction marker"
            } else if serde_json::from_str::<&serde_json::value::RawValue>(&args.0).is_err() {
                "invalid argument JSON"
            } else {
                // A match without the configured literals is a pattern match.
                mask_received_fields(std::slice::from_mut(block), &[])?;
                if masked(block) {
                    "secret pattern"
                } else {
                    "configured secret"
                }
            };
            refusals.push((
                offset,
                MaskedCall {
                    signature,
                    category,
                },
            ));
        }
        *block = checked;
        offset += 1;
    }
    Some(())
}

/// Compare refusals within this process only. Never journal the result.
pub(super) fn signature(args: &str) -> u64 {
    static STATE: LazyLock<RandomState> = LazyLock::new(RandomState::new);

    // Value hashes maps in key order. The requests feature enables arbitrary
    // precision, but decoding a map can still discard shadowed fields.
    match serde_json::from_str::<Value>(args) {
        Ok(value) if fields(&value) == separators(args) => STATE.hash_one((true, value)),
        _ => STATE.hash_one((false, args)),
    }
}

fn fields(value: &Value) -> usize {
    match value {
        Value::Object(map) => map.len() + map.values().map(fields).sum::<usize>(),
        Value::Array(items) => items.iter().map(fields).sum(),
        _ => 0,
    }
}

// Called only on valid JSON. Count colons outside strings before deduplication.
fn separators(args: &str) -> usize {
    let mut bytes = args.bytes();
    let mut quoted = false;
    let mut count = 0;
    while let Some(byte) = bytes.next() {
        match byte {
            b'\\' => {
                bytes.next();
            }
            b'"' => quoted = !quoted,
            b':' if !quoted => count += 1,
            _ => {}
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_types::Json;

    #[test]
    fn only_fixed_categories_survive_even_when_a_key_is_secret() {
        let call = |raw: &str| Block::Call {
            item_id: None,
            id: "reused".into(),
            tool: "read".into(),
            args: Json(raw.into()),
        };
        let mut blocks = [
            call(r#"{"name":"ok"}"#),
            Block::Text("next".into()),
            call(r#"{"nested":{"example-private-917":"ok"}}"#),
            call(r#"{"name":"password=spring882"}"#),
        ];
        let mut refusals = Vec::new();
        mask_fields(&mut blocks, &["example-private-917".into()], &mut refusals).unwrap();
        assert_eq!(refusals.len(), 2);
        assert_eq!(
            (refusals[0].0, refusals[0].1.category),
            (1, "configured secret")
        );
        assert_eq!(
            (refusals[1].0, refusals[1].1.category),
            (2, "secret pattern")
        );
        assert!(!masked(&blocks[0]));
        assert!(masked(&blocks[2]) && masked(&blocks[3]));
    }

    #[test]
    fn compares_decoded_strings_and_unordered_objects() {
        assert_eq!(
            signature(r#"{"a":[{"b":"x\":y","c":1}]}"#),
            signature(r#"{ "a": [ { "c": 1, "\u0062": "x\"\u003ay" } ] }"#),
        );
    }

    #[test]
    fn distinguishes_shadowed_fields_and_precise_numbers() {
        assert_ne!(
            signature(r#"[{"a":1,"\u0061":0}]"#),
            signature(r#"[{"a":2,"\u0061":0}]"#),
        );
        assert_ne!(
            signature(r#"{"a":1.00000000000000001}"#),
            signature(r#"{"a":1.00000000000000002}"#),
        );
    }
}
