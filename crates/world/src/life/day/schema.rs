// SPDX-License-Identifier: MIT
use super::*;

fn object(fields: Value) -> Value {
    let keys: Vec<_> = fields
        .as_object()
        .into_iter()
        .flat_map(|p| p.keys())
        .collect();
    json!({"type":"object","additionalProperties":false,"properties":fields,"required":keys})
}

/// A model can repeat one item without end, so every list has a last place.
fn list(item: Value) -> Value {
    json!({"type":"array","items":item,"maxItems":24})
}

pub(super) fn morning(wake: bool) -> Value {
    let s = json!({"type":"string"});
    let time = json!({"type":"string","pattern":"^([01][0-9]|2[0-3]):[0-5][0-9]$"});
    let next = object(json!({"days":{"type":"integer","minimum":0},"at":time,"place":s,"what":s}));
    let moves = json!({"anyOf":[
        object(json!({"move":{"type":"string","enum":["new"]},"aim":s,"next":{"anyOf":[next,{"type":"null"}]}})),
        object(json!({"move":{"type":"string","enum":["next"]},"plan":s,"next":next})),
        object(json!({"move":{"type":"string","enum":["done"]},"plan":s})),
        object(json!({"move":{"type":"string","enum":["drop"]},"plan":s,"why":s}))
    ]});
    let attempt = object(json!({"at":time,"until":time,"place":s,"what":s,"with":list(s.clone())}));
    let mut fields = json!({"tries":list(attempt),"plans":list(moves)});
    if wake {
        fields["comments"] = list(object(json!({"post":{"type":"integer"},"text":s})));
    }
    object(fields)
}

pub(super) fn night() -> Value {
    let s = json!({"type":"string"});
    let seq = json!({"type":"integer"});
    let went = object(json!({"tick":seq,"text":s}));
    let shift = object(
        json!({"toward":s,"way":{"type":"string","enum":["closer","cooler"]},"because":list(seq),"note":s}),
    );
    let matter = json!({"anyOf":[
        object(json!({"move":{"type":"string","enum":["open"]},"toward":s,"text":s})),
        object(json!({"move":{"type":"string","enum":["settle"]},"matter":s}))
    ]});
    object(
        json!({"went":list(went),"summary":s,"post":{"type":["string","null"]},
        "shifts":list(shift),"matters":list(matter)}),
    )
}
