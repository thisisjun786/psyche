// SPDX-License-Identifier: AGPL-3.0-only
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

/// The same on every day. Which plans a move may name now is in the input, and `schedule`
/// leaves out a move that names any other.
/// On some routes the fields reach the model sorted by name, and it writes `move` first. A
/// kind with an earlier field was then never chosen, so no field may sort before `move`.
pub(super) fn morning(wake: bool) -> Value {
    let s = json!({"type":"string"});
    let time = json!({"type":"string","pattern":"^([01][0-9]|2[0-3]):[0-5][0-9]$"});
    let next = object(json!({"days":{"type":"integer","minimum":0},"at":time,"place":s,"what":s}));
    let kind = |name: &str| json!({"type":"string","enum":[name]});
    let mut moves = vec![object(
        json!({"move":kind("new"),"next":{"anyOf":[next,{"type":"null"}]},"purpose":s}),
    )];
    for (name, more) in [
        ("next", Some(("next", &next))),
        ("done", None),
        ("drop", Some(("why", &s))),
    ] {
        let mut fields = json!({"move":kind(name),"plan":s});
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
        // Room for today's words of the steps that were worded before today.
        fields["reworded"] = list(object(json!({"plan":s,"what":s})));
        fields["reworded"]["description"] =
            json!("Only for the steps in reword. Empty when the input has no reword.");
    }
    object(fields)
}

pub(super) fn night() -> Value {
    let s = json!({"type":"string"});
    let seq = json!({"type":"integer"});
    let went = object(json!({"tick":seq,"text":s}));
    object(
        json!({"went":list(went),"summary":s,"post":{"type":["string","null"]},
        "matters":bond::matters_schema()}),
    )
}
