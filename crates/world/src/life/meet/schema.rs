// SPDX-License-Identifier: AGPL-3.0-only
use serde_json::{Value, json};

fn object(fields: Value) -> Value {
    let keys: Vec<_> = fields
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
        .collect();
    json!({"type":"object","properties":fields,"required":keys,"additionalProperties":false})
}

fn optional(value: Value) -> Value {
    json!({"anyOf":[value,{"type":"null"}]})
}

/// A model can repeat one item without end, so every list has a last place.
fn list(item: Value) -> Value {
    json!({"type":"array","items":item,"maxItems":24})
}

pub(super) fn what() -> Value {
    object(json!({"what":{"type":"string","pattern":crate::prose::FINISHED}}))
}

/// What the witness of a guest's talk answers.
pub(super) fn what_and_terms() -> Value {
    let text = json!({"type":"string"});
    let number = json!({"type":"integer"});
    let held = object(json!({"plan":text,"line":optional(number.clone()),
        "now":{"type":"string","enum":["same","agreed","kept","over"]}}));
    let new = object(json!({"line":number,"yes":optional(number.clone()),
        "ended":optional(number.clone()),"promise":{"type":"boolean"},"what":text}));
    let mut shape = what();
    shape["properties"]["terms"] = object(json!({"held":list(held),"new":list(new)}));
    shape["required"] = json!(["what", "terms"]);
    shape
}

pub(super) fn turn() -> Value {
    let text = json!({"type":"string"});
    let number = json!({"type":"integer"});
    let next = object(json!({"place":text,"what":text,
        "days":{"type":"integer","minimum":0},
        "at":{"type":"string","pattern":"^([01][0-9]|2[0-3]):[0-5][0-9]$"}}));
    let offer = object(json!({"plan":optional(text.clone()),"aim":text,
        "next":optional(next),"over":{"type":"boolean"}}));
    let answer = object(json!({"offer":number,"yes":{"type":"boolean"}}));
    object(
        json!({"say":text,"does":optional(text.clone()),"offer":optional(offer),
        "answer":optional(answer),"mentions":list(number),"leaves":{"type":"boolean"}}),
    )
}

pub(super) fn side() -> Value {
    let text = json!({"type":"string"});
    let number = json!({"type":"integer"});
    let heard = object(json!({"about":number,"text":text}));
    object(
        json!({"spoke":optional(text.clone()),"took":optional(text.clone()),"told":list(text.clone()),"heard":list(heard),
        "matters":crate::life::bond::matters_schema()}),
    )
}

/// A turn in front of several people, where nobody can accept for everyone.
pub(super) fn group_turn() -> Value {
    let text = json!({"type":"string"});
    object(
        json!({"say":text,"does":optional(text.clone()),"mentions":list(json!({"type":"integer"})),
        "leaves":{"type":"boolean"}}),
    )
}

pub(super) fn group_side() -> Value {
    let mut shape = side();
    if let Some(fields) = shape["properties"].as_object_mut() {
        fields.remove("spoke");
    }
    shape["required"] = json!(["took", "told", "heard", "matters"]);
    shape
}
