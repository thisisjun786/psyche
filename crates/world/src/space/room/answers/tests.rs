// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::support::{Dice, src};
use psys_outlets::At;

const WORDS: [&str; 9] = [
    "Latency",
    "rose",
    "from",
    "40",
    "to",
    "95 ms",
    "after",
    "Tuesday's",
    "배포",
];

/// Whatever a model claims of a point, only words that stand in what it cites and may see
/// ground it.
#[test]
fn a_point_is_grounded_by_words_that_stand_in_what_it_cites() {
    let mut found = [0, 0];
    for case in 0..3000 {
        let mut dice = Dice::new(case);
        let text =
            |dice: &mut Dice, n: u64| -> Vec<&str> { (0..n).map(|_| *dice.pick(&WORDS)).collect() };
        let evidence: Vec<_> = (0..1 + dice.below(4))
            .map(|n| {
                let length = 1 + dice.below(12);
                Evidence {
                    files: vec![],
                    id: format!("e{n}"),
                    source: src(&format!("s{n}")),
                    text: text(&mut dice, length).join(" "),
                    to: if dice.flip() {
                        vec![]
                    } else {
                        vec!["ada".into()]
                    },
                }
            })
            .collect();
        let quoted = if dice.below(3) > 0 {
            // Copied out of one, in another case and spacing.
            let of = dice.pick(&evidence).text.clone();
            let words: Vec<_> = of.split(' ').collect();
            let from = dice.below(words.len() as u64) as usize;
            let until = from + 1 + dice.below((words.len() - from) as u64) as usize;
            words[from..until].join("\n ").to_uppercase()
        } else {
            let length = dice.below(5);
            text(&mut dice, length).join(" ")
        };
        let cites: Vec<_> = (0..dice.below(3))
            .map(|_| format!("e{}", dice.below(evidence.len() as u64 + 1)))
            .collect();
        let matter = Matter {
            cause: None,
            id: "m".into(),
            at: At(0),
            by: None,
            question: "Why?".into(),
            source: None,
            evidence,
        };
        let raw = json!({"answer":"So.","unknowns":[],"conditions":[],"disputes":[],
            "points":[{"claim":"So.","evidence":cites,"quote":quoted,"grounded":true}]});
        let raw = raw.to_string();
        for reader in [Some("ada"), Some("ben"), None] {
            let read = match reader {
                Some(id) => opinion(&matter, id, &raw).unwrap()["points"][0]["grounded"] == true,
                None => Advice::read(&matter, &raw).unwrap().points[0].grounded,
            };
            // The plain rule, from what this reader was shown.
            let shown = matter.shown(reader);
            let shown = shown["evidence"].as_array().unwrap();
            let same = |s: &str| {
                let words: Vec<_> = s.split_whitespace().map(str::to_lowercase).collect();
                words.join(" ")
            };
            let of = |id: &String| {
                let item = shown.iter().find(|e| e["id"] == json!(id))?;
                Some(same(item["text"].as_str().unwrap()))
            };
            let texts: Option<Vec<_>> = cites.iter().map(of).collect();
            let quote = same(&quoted);
            let stands = texts.is_some_and(|texts| {
                let long = quote.len() >= 8 || texts.contains(&quote);
                !quote.is_empty() && long && texts.iter().any(|text| text.contains(&quote))
            });
            assert_eq!(read, stands, "case {case}, {reader:?}: {raw}");
            found[usize::from(read)] += 1;
        }
    }
    assert!(found.iter().all(|&n| n > 500), "{found:?}");
}
