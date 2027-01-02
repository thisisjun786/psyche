// SPDX-License-Identifier: AGPL-3.0-only
//! A core of its own talks over the JSONL pipe with `psyche-system` alone.
use psyche_system::outlets::{
    Owner,
    host::{Delivery, Slot, Work},
};
use serde_json::{Value, json};

struct Note(String);

impl Work for Note {
    fn words(&mut self, _: Delivery, text: &str) -> bool {
        self.0.push_str(text);
        true
    }

    fn stop(&mut self) -> bool {
        true
    }
}

#[test]
fn a_core_drives_a_session_over_the_pipe() {
    let owner = Owner::new("harbor", "ann", "mara").unwrap();
    let mut slot = Slot::new(owner, "pier").unwrap();
    assert_eq!(slot.ready()["type"], "ready");
    let mut ask = |request: Value| {
        let line = format!("{request}\n");
        slot.request(line.as_bytes(), |key, _, text| {
            assert_eq!(key.name, "pier");
            Some(Note(text.into()))
        })
    };
    let begun = ask(json!({"type":"prompt","id":1,"text":"Check the tide."})).unwrap();
    assert_eq!(begun["type"], "accepted", "{begun}");
    let again = ask(json!({"type":"nonsense","id":2})).unwrap();
    assert_eq!(again["type"], "error", "{again}");
    assert_eq!(slot.work().unwrap().0, "Check the tide.");
}
