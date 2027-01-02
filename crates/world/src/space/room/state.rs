// SPDX-License-Identifier: AGPL-3.0-only
//! What a long talk comes down to. Its earlier turns are not sent again with every new one. Code
//! keeps what they settled, what they left open and the evidence they named, and only the recent
//! turns go out word for word.
use serde_json::{Value, json};

/// This many recent turns always stay whole. A talk that cannot get longer keeps no marks.
pub(super) const RECENT: usize = 8;

/// Whether a talk of at most this many turns can outgrow [`RECENT`].
pub(super) fn long(limit: u32) -> bool {
    usize::try_from(limit).map_or(true, |limit| limit > RECENT)
}

fn texts<'a>(turn: &'a Value, name: &str) -> impl Iterator<Item = &'a str> + use<'a> {
    let marks = turn[name].as_array().into_iter().flatten();
    marks.filter_map(Value::as_str)
}

fn add(all: &mut Vec<String>, text: &str) {
    if !all.iter().any(|known| known == text) {
        all.push(text.into());
    }
}

/// The turns as the next speaker reads them: `so_far` for those that are only kept in short, and
/// the rest whole. The cut moves by [`RECENT`] turns at a time, so in between each request begins
/// with the one before it.
pub(super) fn shown(turns: &[&Value]) -> (Option<Value>, Vec<Value>) {
    let whole =
        |turn: &&Value| json!({"by":turn["by"],"say":turn["say"],"evidence":turn["evidence"]});
    let cut = (turns.len() / RECENT).saturating_sub(1) * RECENT;
    let (early, recent) = turns.split_at(cut);
    let recent = recent.iter().map(whole).collect();
    if early.is_empty() {
        return (None, recent);
    }
    let (mut settled, mut open, mut evidence) = (vec![], vec![], vec![]);
    for turn in early {
        for text in texts(turn, "settles") {
            add(&mut settled, text);
        }
        for text in texts(turn, "opens") {
            add(&mut open, text);
        }
        // An issue is closed by the words it was opened with.
        open.retain(|issue| !texts(turn, "closes").any(|closed| closed == issue));
        for id in texts(turn, "evidence") {
            add(&mut evidence, id);
        }
    }
    let so_far = json!({"turns":early.len(),"settled":settled,"open":open,"evidence":evidence});
    (Some(so_far), recent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(n: usize) -> Value {
        let mut turn =
            json!({"by":"ada","say":format!("line {n}"),"evidence":["load"],"done":false});
        if n == 1 {
            turn["opens"] = json!(["Who pays?", "Who moves it?"]);
        }
        if n == 3 {
            turn["settles"] = json!(["We leave in May."]);
            turn["closes"] = json!(["Who pays?"]);
        }
        turn
    }

    #[test]
    fn a_long_talk_goes_out_as_what_it_settled_and_its_last_turns() {
        let turns: Vec<_> = (0..40).map(turn).collect();
        let mut longest = 0;
        for end in 0..turns.len() {
            let (so_far, recent) = shown(&turns[..end].iter().collect::<Vec<_>>());
            longest = longest.max(recent.len());
            let left = so_far
                .as_ref()
                .map_or(0, |so_far| so_far["turns"].as_u64().unwrap());
            assert_eq!(usize::try_from(left).unwrap() + recent.len(), end);
            assert!(recent.len() >= end.min(RECENT));
            if let Some(so_far) = so_far {
                assert_eq!(so_far["settled"], json!(["We leave in May."]));
                assert_eq!(so_far["open"], json!(["Who moves it?"]));
                assert_eq!(so_far["evidence"], json!(["load"]));
            }
        }
        assert!(longest < 2 * RECENT, "{longest}");
    }

    #[test]
    fn each_request_begins_with_the_one_before_until_the_cut_moves() {
        let turns: Vec<_> = (0..40).map(turn).collect();
        let sent = |end: usize| {
            let (so_far, recent) = shown(&turns[..end].iter().collect::<Vec<_>>());
            let text = json!({"so_far":so_far,"turns":recent}).to_string();
            text.trim_end_matches("]}").to_owned()
        };
        let kept = (1..turns.len()).filter(|end| sent(*end).starts_with(&sent(end - 1)));
        // 39 steps, and the cut moves at 16, 24 and 32.
        assert_eq!(kept.count(), 36);
    }
}
