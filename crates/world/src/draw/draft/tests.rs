// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Modified from the strict parser tests in world/runner.rs.

use super::*;

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn pair_exchange_parser_accepts_strict_json_and_rejects_transcripts_scores_and_absent_agents() {
    let allowed = ["alpha", "beta"];
    let ok = Exchange::checked(
            r#"```json
{"summary":"Compared field-guide sketches over tea.","agreement":null,"mood_shift":"calm","tags":["sketching"],"participant_views":{"alpha":"Warm talk about botanical ink.","beta":"Brief polite catch-up."},"peer_updates":[{"agent_id":"alpha","peer_agent_id":"beta","effect":"closer","note":"Easy conversation."}]}
```"#,
            allowed,
        )
        .unwrap();
    assert_eq!(ok.peer_updates.len(), 1);
    assert_eq!(ok.peer_updates[0].effect, Effect::Closer);
    assert_eq!(ok.agreement, None);

    for bad in [
        r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b"},"peer_updates":[],"transcript":["a: hi"]}"#,
        r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b"},"peer_updates":[],"room_id":"r1"}"#,
        r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b"},"peer_updates":[],"origin":"real"}"#,
        r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b"},"peer_updates":[{"agent_id":"alpha","peer_agent_id":"beta","effect":"closer","note":"x","score":0.8}]}"#,
        r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b","gamma":"leaked"},"peer_updates":[]}"#,
        r#"{"summary":"ok","participant_views":{"alpha":"a"},"peer_updates":[]}"#,
        r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b"},"peer_updates":[{"agent_id":"alpha","peer_agent_id":"gamma","effect":"closer","note":"x"}]}"#,
        r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b"},"peer_updates":[{"agent_id":"alpha","peer_agent_id":"beta","effect":"closer","note":"one"},{"agent_id":"alpha","peer_agent_id":"beta","effect":"cooler","note":"dup"}]}"#,
        r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b"},"peer_updates":[{"agent_id":"alpha","peer_agent_id":"alpha","effect":"closer","note":"self"}]}"#,
        r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b"},"peer_updates":[],"work_authority":"approve"}"#,
        "plain text instead of json",
    ] {
        assert!(
            Exchange::checked(bad, allowed).is_err(),
            "expected rejection for: {bad}"
        );
    }
}

#[test]
fn day_entry_parser_enforces_schema_and_observed_refs() {
    let ref_ok = String::from("record:7@1");
    let allowed = set(&[&ref_ok]);
    let ok = Entry::checked(
            &format!(
                r#"{{"cause":"next_day_walk","summary":"Sketched by the canal.","detail":"Still recalling the quiet chat.","made_from":["{ref_ok}","{ref_ok}"]}}"#
            ),
            &allowed,
        )
        .unwrap();
    assert_eq!(ok.made_from, BTreeSet::from([ref_ok]));

    for bad in [
        r#"{"cause":"c","summary":"s","detail":"d","made_from":["world:event:00000000-0000-0000-0000-000000000099@1"]}"#,
        r#"{"cause":"c","summary":"s","detail":"d","origin":"real"}"#,
        r#"{"cause":"c","summary":"s","detail":"d","affection_step":2}"#,
        r#"{"cause":" ","summary":"s","detail":"d"}"#,
    ] {
        assert!(
            Entry::checked(bad, &allowed).is_err(),
            "expected rejection for: {bad}"
        );
    }
}
