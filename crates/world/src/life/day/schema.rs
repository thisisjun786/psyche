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

/// A move can name only a plan it may change now, so nothing meant is lost on the wrong one.
/// On some routes the fields reach the model sorted by name, and it writes `move` first. A
/// kind with an earlier field was then never chosen, so no field may sort before `move`.
pub(super) fn morning(wake: bool, [next_of, done_of, drop_of]: [Vec<&PlanId>; 3]) -> Value {
    let s = json!({"type":"string"});
    let time = json!({"type":"string","pattern":"^([01][0-9]|2[0-3]):[0-5][0-9]$"});
    let next = object(json!({"days":{"type":"integer","minimum":0},"at":time,"place":s,"what":s}));
    let one_of = |ids: &[&PlanId]| json!({"type":"string","enum":ids});
    let mut moves = vec![object(
        json!({"move":one_of(&[&"new".into()]),"next":{"anyOf":[next,{"type":"null"}]},"purpose":s}),
    )];
    for (kind, ids, more) in [
        ("next", next_of, Some(("next", &next))),
        ("done", done_of, None),
        ("drop", drop_of, Some(("why", &s))),
    ] {
        if ids.is_empty() {
            continue;
        }
        let mut fields = json!({"move":one_of(&[&kind.into()]),"plan":one_of(&ids)});
        if let Some((name, value)) = more {
            fields[name] = value.clone();
        }
        moves.push(object(fields));
    }
    let moves = json!({"anyOf":moves});
    let attempt = object(json!({"at":time,"until":time,"place":s,"what":s,"with":list(s.clone())}));
    let mut fields = json!({"tries":list(attempt),"plans":list(moves)});
    if wake {
        fields["comments"] = list(object(json!({"post":{"type":"integer"},"text":s})));
    }
    object(fields)
}

/// Room for today's words of the steps that were worded before today.
pub(super) fn reworded(morning: &mut Value, plans: Vec<&PlanId>) {
    let one = json!({"plan":{"type":"string","enum":plans},"what":{"type":"string"}});
    morning["properties"]["reworded"] = list(object(one));
    if let Some(all) = morning["required"].as_array_mut() {
        all.push(json!("reworded"));
    }
}

pub(super) fn night() -> Value {
    let s = json!({"type":"string"});
    let seq = json!({"type":"integer"});
    let went = object(json!({"tick":seq,"text":s}));
    let shift = object(
        json!({"toward":s,"way":{"type":"string","enum":["closer","cooler"]},"because":list(seq),"note":s}),
    );
    object(
        json!({"went":list(went),"summary":s,"post":{"type":["string","null"]},
        "shifts":list(shift),"matters":bond::matters_schema()}),
    )
}
