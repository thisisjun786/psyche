// SPDX-License-Identifier: AGPL-3.0-only
use psys_outlets::model::{Format, ModelError, Request, Wire};
use psys_outlets::wire::{affinity, wire};

pub fn render(request: &Request) -> Result<Wire, ModelError> {
    let account = affinity(request, b"runtime-tests");
    wire(request, Format::Messages, &account)
}

#[allow(dead_code)] // Not every scene reads the first words.
pub fn input(wire: &Wire) -> String {
    let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
    let first = &body["messages"][0];
    assert_eq!(first["role"], "user");
    let block = &first["content"][0];
    assert_eq!(block["type"], "text");
    block["text"].as_str().unwrap().to_owned()
}
