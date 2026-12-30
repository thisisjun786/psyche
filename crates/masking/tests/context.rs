// SPDX-License-Identifier: AGPL-3.0-only
use psys_masking::rules::{
    SECRET, captured, captured_json, file_content, model_content, undecided_start,
};
use serde_json::json;

#[test]
fn an_ambiguous_value_needs_context_only_in_model_text() {
    for text in [
        "4111111111111111",
        "let id = 378282246310005;",
        "discard 4111111111111111",
        "The key: version2026",
        "토큰 model2026",
    ] {
        assert_eq!(model_content(text), text);
        assert_ne!(file_content(text, false), text);
        assert_ne!(captured(text), text);
    }
    for text in [
        "1998.9999999999997726",
        "billing total 0.4111111111111111",
        r#"{"billing":0.4111111111111111}"#,
    ] {
        assert_eq!(model_content(text), text);
        assert_eq!(captured(text), text);
    }
}

#[test]
fn decoded_values_and_nested_arguments_keep_their_text_policy() {
    for text in [
        r#"{ "args": [4111111111111111, ["4111111111111111"]] }"#,
        r#"["411111111111111\u0031", {"id":4111111111111111}]"#,
        r#"{"log":"The key: version2026","id":"411111111111111\u0031"}"#,
        r#"{"payload":"{\"id\":4111111111111111}"}"#,
    ] {
        assert_eq!(model_content(text), text);
        let value = serde_json::from_str(text).unwrap();
        assert_ne!(captured_json(&value), value);
    }
    let args = json!({
        "id": 4111111111111111_u64,
        "args": {"payment": ["4111111111111111", [4111111111111111_u64]]},
        "payload": r#"{"card":"4111111111111111"}"#,
    });
    let masked = model_content(&args.to_string());
    let parsed: serde_json::Value = serde_json::from_str(&masked).unwrap();
    assert_eq!(parsed["id"], args["id"]);
    assert_eq!(parsed["args"]["payment"], json!([SECRET, [SECRET]]));
    assert!(!parsed["payload"].to_string().contains("4111111111111111"));
}

#[test]
fn evidence_for_a_card_or_credential_still_hides_the_value() {
    for (prefix, value) in [
        ("", "4111 1111 1111 1111"),
        ("", "3782-822463-10005"),
        ("card: ", "4111111111111111"),
        ("payment ", "4111111111111111"),
        ("Billing: ", "4111111111111111"),
        ("카드 번호는 ", "4111111111111111"),
        ("Paid with ", "4111111111111111"),
        ("account number: ", "98237065432"),
        ("", "900101-1234567"),
        ("password=", "winter774"),
        ("key=", "version2026"),
        ("client_secret = ", "winter774"),
        ("key = ", "kJ8x2LpQ9zWm=="),
        ("The key: ", "kJ8x2LpQ9zWm"),
        ("토큰 ", "kJ8x2LpQ9zWm"),
    ] {
        let text = format!("{prefix}{value}");
        let expected = format!("{prefix}{SECRET}");
        assert_eq!(model_content(&text), expected, "{text}");
        for (i, _) in text.char_indices() {
            let chunk = &text[..i];
            let visible = model_content(&chunk[..undecided_start(chunk)]);
            assert!(expected.starts_with(&visible), "{chunk} emitted {visible}");
        }
    }
}

#[test]
fn escaped_package_names_keep_their_original_secret_ancestor() {
    let text = "password: {\n  note: {},\n  \"input-\\u006ftp\": \"^1.2.4\"\n}\n";
    let public = text.replace("password", "dependencies");
    assert!(!model_content(text).contains("^1.2.4"));
    assert!(!file_content(text, false).contains("^1.2.4"));
    assert_eq!(model_content(&public), public);
    assert_eq!(file_content(&public, false), public);
}

#[test]
fn a_stream_can_release_closed_secret_sections() {
    for (open, close) in [
        ("[password]\nnote = 'ok'\n", "[dependencies]\n"),
        ("password:\n  note: ok\n", "public: 42\n"),
        ("password: {\n  note: {},\n}\n", "public: 42\n"),
        ("password = \"\"\"\nexample\n", "\"\"\"\n"),
    ] {
        assert!(psys_masking::rules::continues_line(open), "{open}");
        assert!(
            !psys_masking::rules::continues_line(&format!("{open}{close}")),
            "{open}{close}"
        );
    }
}

#[test]
fn early_field_checks_preserve_token_markers() {
    let text = format!(r#"{{"api_token":"sk-{}"}}"#, "z".repeat(30));
    let expected = r#"{"api_token":"«redacted:sk-…»"}"#;
    assert_eq!(model_content(&text), expected);
    assert_eq!(file_content(&text, false), expected);
}

#[test]
fn a_stream_retains_payment_context_until_the_value_arrives() {
    for label in ["card", "payment", "Billing", "Paid with", "결제"] {
        let line = format!("{label}\n");
        assert!(psys_masking::rules::continues_line(&line), "{label}");
        assert_eq!(
            model_content(&format!("{line}4111111111111111")),
            format!("{line}{SECRET}")
        );
    }
    for text in [
        r#"{"paym\u0065nt":4111111111111111}"#,
        r#"{"args":{"card":["411111111111111\u0031"]}}"#,
        r#"{"id":"411111111111111\u0031"}"#,
        r#"{"log":"The key: version2026"}"#,
    ] {
        let expected = model_content(text);
        for (i, _) in text.char_indices() {
            let chunk = &text[..i];
            let visible = model_content(&chunk[..undecided_start(chunk)]);
            assert!(expected.starts_with(&visible), "{chunk} emitted {visible}");
        }
    }
}
