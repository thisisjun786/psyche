// SPDX-License-Identifier: AGPL-3.0-only
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as URL};
use psys_masking::rules::{SECRET, captured, file_content, stored, undecided_start};

#[test]
fn only_compact_tokens_with_json_objects_are_secrets() {
    let header = URL.encode(r#"{"alg":"HS256"}"#);
    let payload = URL.encode(r#"{"sub":"fixture"}"#);
    let signature = URL.encode(b"test signature");
    let token = format!("{header}.{payload}.{signature}");
    for text in [
        header.clone(),
        format!("{header}.{payload}"),
        format!("{header}.{payload}.A"),
        format!("{header}.{payload}.{signature}.extra"),
        format!("{header}.{}.{signature}", URL.encode("[]")),
        format!("{header}.{}.{signature}", URL.encode("not JSON")),
        format!("{}.{payload}.{signature}", URL.encode(r#"{"broken":"#)),
        format!("eyJ1234567890.{payload}.{signature}"),
    ] {
        assert_eq!(file_content(&text, false), text);
        assert_eq!(captured(&text), text);
    }
    for text in [
        token,
        format!("{}.e30.YQ", URL.encode(r#"{"a":1}"#)),
        format!("{}.e30.", URL.encode(r#"{"alg":"none"}"#)),
        format!("{}.e30.YQ", URL.encode("{\n}")),
    ] {
        for prefix in ["new-", "eyJexample-", "key=", "ewallet.", "eyJfake.part."] {
            assert_eq!(
                stored(&format!("{prefix}{text}")),
                format!("{prefix}{SECRET}")
            );
        }
        assert_eq!(stored(&text), SECRET);
        assert_eq!(psys_masking::rules::model_content(&text), SECRET);
        assert_eq!(captured(&text), SECRET);
        assert_eq!(file_content(&text, true), SECRET);
        assert_eq!(
            file_content(&format!("use {text}."), false),
            format!("use {SECRET}.")
        );
        for end in 1..text.len() {
            assert_eq!(undecided_start(&text[..end]), 0);
        }
    }
}
