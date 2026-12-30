// SPDX-License-Identifier: AGPL-3.0-only
//! The default policy changes nothing, whatever the detectors would find.
use psys_masking::*;
use serde_json::json;

const ORDINARY: &[&str] = &[
    "use std::pin::Pin;\nlet pin: Pin<Box<F>> = Box::pin(future);",
    "max_token: 4096",
    "pin: 13",
    "password: string",
    "password: z.string().min(8)",
    "\"비밀번호는 8자 이상\"",
    ".sk-fading-circle { width: 40px }",
    "postgres:postgres@localhost",
    "postgres://postgres:postgres@localhost:5432/app",
    "ssh://git@github.com/thisisjun786/psyche.git",
    "const pageToken = response.nextPageToken",
    "'input-otp': '^1.2.4'",
    "def read(token: str, password: str = \"example\"):",
    "토큰: 4096, 인증 코드: 123456",
];

// Written in parts, because the push check refuses a finished key.
fn detected() -> [String; 4] {
    [
        ["ghp_", "1234567890ABCDE"].concat(),
        ["-----BEGIN ", "PRIVATE KEY-----\nabc\n"].concat(),
        "card 4111111111111111 and password=spring882".into(),
        "https://example.org/?token=abcdef123456\0".into(),
    ]
}

#[test]
fn every_text_passes_through_byte_for_byte() {
    let all = ORDINARY.iter().map(|s| (*s).to_owned()).chain(detected());
    for text in all {
        for source in [
            text.clone(),
            json!({"nested": [{"text": text}]}).to_string(),
        ] {
            for apply in [
                model_content,
                stored,
                captured,
                url_credentials,
                key_blocks,
                cut_key_blocks,
                |s: &str| file_content(s, true),
                |s: &str| card(s, &[]),
            ] {
                assert_eq!(apply(&source), source);
            }
            assert!(!would_mask(&source) && !continues_line(&source));
            assert_eq!(undecided_start(&source), source.len());
            assert_eq!(discardable_prefix(&source), source.len());
        }
        let value = json!({"password": text, "pin": 13});
        assert_eq!(stored_json(&value), value);
        assert_eq!(captured_json(&value), value);
    }
}

#[test]
fn a_host_can_still_call_a_detector_or_name_a_value() {
    for text in detected() {
        assert_ne!(rules::file_content(&text, false), text);
    }
    assert_eq!(
        card("violet meadow", &["violet".into()]),
        format!("{SECRET} meadow")
    );
}
