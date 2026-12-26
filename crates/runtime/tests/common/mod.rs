// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_model::wire::{affinity, wire};
use psyche_outlets::model::{Format, ModelError, Request, Wire};

pub fn render(request: &Request) -> Result<Wire, ModelError> {
    let account = affinity(request, b"runtime-tests");
    wire(request, Format::Messages, &account)
}

pub fn input(wire: &Wire) -> String {
    let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
    let first = &body["messages"][0];
    assert_eq!(first["role"], "user");
    let block = &first["content"][0];
    assert_eq!(block["type"], "text");
    block["text"].as_str().unwrap().to_owned()
}
