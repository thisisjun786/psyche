// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

#[test]
fn a_numeric_suffix_does_not_promote_a_different_measurement() {
    let mut m = material();
    m.fresh[0] = claim(11, "11 kg", 11);
    m.near = (1..=10)
        .map(|seq| claim(seq, &format!("{seq} kg"), 1))
        .collect();
    let q = Period.ask(&m, NOW);
    let rows: Vec<Value> = serde_json::from_str(&q[0].input).unwrap();
    let values: Vec<_> = rows
        .iter()
        .map(|p| p["old"]["relation"]["object"].as_str().unwrap())
        .collect();
    assert_eq!(values, ["7 kg", "8 kg", "9 kg", "10 kg"]);
}

#[test]
fn unsegmented_text_can_share_a_topic_without_a_structured_name() {
    let mut m = material();
    for (row, text) in [
        (&mut m.near[0], "ミナは天文研究会に入った。"),
        (&mut m.fresh[0], "昨日ミナが天文研究会をやめた。"),
    ] {
        row.claim.holder = "ミナ".into();
        row.claim.text = text.into();
        row.claim.relation = None;
        row.claim.about.clear();
    }
    assert_eq!(Period.ask(&m, NOW).len(), 1);
}

#[test]
fn holder_and_incidental_words_do_not_link_opinions() {
    let mut m = material();
    for (row, text) in [
        (&mut m.near[0], "Nia thinks the lake is cold."),
        (&mut m.fresh[0], "Nia thinks the soup is nice."),
    ] {
        row.claim.text = text.into();
        row.claim.kind = Kind::Opinion;
        row.claim.relation = None;
    }
    assert!(Period.ask(&m, NOW).is_empty());
    m.near[0].claim.about.push("湖".into());
    m.fresh[0].claim.about.push("湖".into());
    assert_eq!(Period.ask(&m, NOW).len(), 1);
}

#[test]
fn a_matching_slot_survives_a_crowd_of_later_mentions() {
    let mut m = material();
    m.fresh[0].seq = 20;
    m.fresh[0].claim.about.push("Kyoto".into());
    for seq in 2..18 {
        let mut row = claim(seq, "Kyoto", 1);
        row.claim.relation = None;
        row.claim.text = format!("Nia visited Kyoto on trip {seq}");
        row.claim.about.push("Kyoto".into());
        m.near.push(row);
    }
    let q = Period.ask(&m, NOW);
    m.near.reverse();
    assert_eq!(Period.ask(&m, NOW), q);
    let rows: Vec<Value> = serde_json::from_str(&q[0].input).unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["old"]["text"], "Nia lives in Oslo.");
}
