// SPDX-License-Identifier: AGPL-3.0-only
//! Invented people and places shared by the tests of every part.
use super::ledger::*;
use psys_outlets::{
    At, Json, Owner,
    commit::{Proposal, Record, StepKey},
    run::CallProfile,
};
use serde_json::json;

pub const MINUTE: Ms = 60_000;
pub const HOUR: Ms = 60 * MINUTE;
/// Local midnight, 2 March 2026, nine hours ahead of UTC.
pub const MIDNIGHT: Ms = 1_772_377_200_000;

/// The instant of a local hour and minute on the nth day of the setting.
pub fn at(day: u64, hour: u64, minute: u64) -> Ms {
    MIDNIGHT + (day * 24 + hour) * HOUR + minute * MINUTE
}

/// Four people. `reed` and `kite` know each other and something stands between
/// them. Nobody else has met. Everybody lives alone.
pub fn setting() -> Setting {
    let person = |id: &str, character: &str, voice: &str, wakes, sleeps| Character {
        id: id.into(),
        name: id.into(),
        character: character.into(),
        voice: voice.into(),
        home: format!("{id}-home"),
        knows: vec![format!("The spare key of {id}-home hangs behind the door.")],
        wants: vec![],
        secrets: vec![],
        wakes,
        sleeps,
        outside: false,
    };
    let place = |id: &str, open: &[(u32, u32)]| Place {
        id: id.into(),
        name: id.into(),
        open: open.to_vec(),
    };
    Setting {
        owner: Owner::new("archive", "visitor", "world").unwrap(),
        profile: CallProfile::new("scripted", "low"),
        begin: MIDNIGHT,
        utc_offset_min: 540,
        cast: vec![
            person(
                "fern",
                "Repairs clocks and hates waiting.",
                "Dry.",
                420,
                1380,
            ),
            person("kite", "Draws coastal maps.", "Quick, teasing.", 480, 30),
            person("moss", "Bakes before dawn.", "Warm and blunt.", 300, 1260),
            person("reed", "Keeps precise tide records.", "Careful.", 450, 1410),
        ],
        places: vec![
            place("cafe", &[(540, 1320)]),
            place("pier", &[]),
            place("fern-home", &[]),
            place("kite-home", &[]),
            place("moss-home", &[]),
            place("reed-home", &[]),
        ],
        travel_min: vec![("cafe".into(), "pier".into(), 20)],
        ties: vec![
            Tie {
                from: "reed".into(),
                toward: "kite".into(),
                stance: "Trusts the eye, not the promises.".into(),
                unsettled: Some("Kite lost a borrowed tide book.".into()),
            },
            Tie {
                from: "kite".into(),
                toward: "reed".into(),
                stance: "Likes the calm.".into(),
                unsettled: None,
            },
        ],
        seeds: vec![Seed {
            agent: "reed".into(),
            day: 0,
            aim: "Chart one full week of tides at the pier.".into(),
        }],
        promises: vec![],
        rules: Rules::default(),
    }
}

pub fn record(seq: Seq, key: &str, at: Ms, body: &Body) -> Record {
    let mut value = serde_json::to_value(body).unwrap();
    value["v"] = json!(VERSION);
    Record {
        seq,
        engine: "world".into(),
        owner: setting().owner,
        key: StepKey(key.into()),
        proposal: Proposal {
            kind: format!("{}{}", super::KIND, value["kind"].as_str().unwrap()),
            at: At(at),
            body: Json(value.to_string()),
            made_from: vec![],
        },
    }
}

/// Applies the bodies in order, numbered from 1.
pub fn fold(setting: &Setting, bodies: &[(String, Ms, Body)]) -> Life {
    let mut life = Life::start(setting);
    for (n, (key, at, body)) in bodies.iter().enumerate() {
        life.apply(setting, &record(n as Seq + 1, key, *at, body))
            .unwrap();
    }
    life
}
