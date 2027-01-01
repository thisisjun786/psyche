// SPDX-License-Identifier: AGPL-3.0-only
use psys::protocol::{Event, Request, receive};
use serde_json::Value;

#[test]
fn every_published_line_is_a_typed_round_trip() {
    let mut blocks = include_str!("../PROTOCOL.md")
        .split("```jsonl\n")
        .skip(1)
        .map(|s| s.split_once("```").unwrap().0.lines());
    for line in blocks.next().unwrap() {
        let wire = format!("{line}\n");
        let request = receive(&mut wire.as_bytes()).unwrap().unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::from_str::<Value>(line).unwrap()
        );
    }
    for line in blocks.next().unwrap() {
        let event: Event = serde_json::from_str(line).unwrap();
        let mut output = vec![];
        event.send(&mut output).unwrap();
        assert_eq!(output.iter().filter(|b| **b == b'\n').count(), 1);
        assert_eq!(
            serde_json::from_slice::<Value>(&output).unwrap(),
            serde_json::from_str::<Value>(line).unwrap()
        );
    }
}

#[test]
fn reject_invalid_lines_without_echo_or_loss_of_the_next_command() {
    let mut bytes = vec![b'x'; 1_048_577];
    bytes.extend_from_slice(br#"
{"type":"decision","id":1,"run":"r","act":1,"revision":2,"permission":"p","allow":true,"arguments":"hidden"}
{"type":"decision","id":2,"run":"r","act":1,"revision":2,"permission":"p","allow":true,"allow":false}
{"type":"decision","id":3,"run":"r","act":1,"revision":2,"permission":"p","allow":true,"refusal_reason":"hidden"}
{"type":"decision","id":3,"act":1,"revision":2,"permission":"p","allow":true}
{"type":"words","id":3,"run":"r","when":"later","text":"hidden"}
{"type":"prompt","id":4,"text":" "}
{"type":"stop","id":0,"run":"r"}
{"type":"status","id":7}
{"type":"prompt","id":8,"text":"hidden"}"#);
    let mut input = bytes.as_slice();
    for _ in 0..8 {
        let error = receive(&mut input).unwrap().unwrap().unwrap_err();
        assert!(!serde_json::to_string(&error).unwrap().contains("hidden"));
    }
    assert_eq!(
        receive(&mut input).unwrap(),
        Some(Ok(Request::Status { id: 7 }))
    );
    assert!(receive(&mut input).unwrap().unwrap().is_err());
    assert!(receive(&mut input).unwrap().is_none());
}

#[test]
fn a_message_can_be_files_alone_and_names_them_by_their_whole_path() {
    let read = |files: &[&str], text: &str| {
        let line = serde_json::json!({"type": "prompt", "id": 1, "text": text, "files": files});
        let line = format!("{line}\n");
        receive(&mut line.as_bytes()).unwrap().unwrap().is_ok()
    };
    assert!(read(&["/home/sam/plan.pdf"], ""));
    assert!(read(&[], "Summarize it."));
    assert!(!read(&[], " "));
    assert!(!read(&["plan.pdf"], "Summarize it."));
}
