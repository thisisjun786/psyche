// SPDX-License-Identifier: AGPL-3.0-only
use psyche_permission::{Gate, Rules};
use psyche_types::{Call, Kind, Owner, SessionKey};

pub(crate) fn key(name: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: name.into(),
    }
}

struct Reads;
impl Rules for Reads {
    fn may(&self, _: &SessionKey, call: &Call, said_yes: bool) -> Option<bool> {
        (call.act.kind == Kind::Read || said_yes).then_some(true)
    }
}

pub(crate) fn gate() -> Gate {
    Gate::new(Box::new(Reads))
}
