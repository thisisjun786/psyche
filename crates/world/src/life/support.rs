// SPDX-License-Identifier: AGPL-3.0-only
//! Invented people and places shared by the tests of every part.
use super::ledger::*;
use crate::voices::{Minds, Toward, Voice};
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
    let person = |id: &str, wakes, sleeps| Character {
        id: id.into(),
        name: id.into(),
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
            person("fern", 420, 1380),
            person("kite", 480, 30),
            person("moss", 300, 1260),
            person("reed", 450, 1410),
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
                unsettled: Some("Kite lost a borrowed tide book.".into()),
            },
            Tie {
                from: "kite".into(),
                toward: "reed".into(),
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

/// How those four are, as whoever keeps the voices has it.
pub fn minds() -> Minds {
    let voice = |id: &str, perspective: &str, tone: &str, toward: Option<(&str, &str)>| Voice {
        agent: id.into(),
        perspective: perspective.into(),
        tone: tone.into(),
        sources: vec![],
        feelings: vec![],
        toward: toward
            .into_iter()
            .map(|(to, closeness)| {
                let toward = Toward {
                    closeness: Some(closeness.into()),
                    spoke: None,
                    at_work: None,
                };
                (to.into(), toward)
            })
            .collect(),
    };
    Minds {
        voices: std::sync::Arc::new(vec![
            voice("fern", "Repairs clocks and hates waiting.", "Dry.", None),
            voice(
                "kite",
                "Draws coastal maps.",
                "Quick, teasing.",
                Some(("reed", "Likes the calm.")),
            ),
            voice("moss", "Bakes before dawn.", "Warm and blunt.", None),
            voice(
                "reed",
                "Keeps precise tide records.",
                "Careful.",
                Some(("kite", "Trusts the eye, not the promises.")),
            ),
        ]),
        remembered: vec![],
    }
}

impl Minds {
    /// Changes how one of them is.
    pub fn with(mut self, id: &str, change: impl FnOnce(&mut Voice)) -> Self {
        let voices = std::sync::Arc::make_mut(&mut self.voices);
        change(voices.iter_mut().find(|v| v.agent == id).unwrap());
        self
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
