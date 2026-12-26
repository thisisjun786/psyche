// SPDX-License-Identifier: MIT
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
    object(json!({"what":{"type":"string"}}))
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
    let cause = json!({"anyOf":[{"type":"string","enum":["this"]},number]});
    let shift = object(
        json!({"toward":text,"way":{"type":"string","enum":["closer","cooler"]},
        "because":list(cause),"note":text}),
    );
    let open = object(json!({"move":{"type":"string","enum":["open"]},"toward":text,"text":text}));
    let settle = object(json!({"move":{"type":"string","enum":["settle"]},"matter":text}));
    object(
        json!({"felt":text,"told":list(text.clone()),"heard":list(heard),
        "shifts":list(shift),"matters":list(json!({"anyOf":[open,settle]}))}),
    )
}
