// SPDX-License-Identifier: AGPL-3.0-only
use psys_masking::rules::{SECRET, captured, file_content, luhn, undecided_start};

#[test]
fn a_decimal_fraction_is_not_a_payment_card() {
    assert!(luhn("9999999999997726"));
    for text in [
        "1998.9999999999997726",
        "3.14159265358979323846",
        "score = -0.4111111111111111.",
        "(+12.378282246310005)",
        "6.5555555555554444e-23 and 1.9999999999997726E+7",
        "2026-12-28T09:30:12.9999999999997726+09:00",
        "epoch 1790000000.5555555555554444",
        r#"{ "type":"riya_reasoning", "reasoning_content":"result = 1998.9999999999997726" }"#,
        r#"{"value":1998.9999999999997726,"time":0.4111111111111111}"#,
    ] {
        assert_eq!(file_content(text, false), text);
        assert_eq!(captured(text), text);
    }
}

#[test]
fn decimal_context_does_not_disable_other_masks() {
    for (text, masked) in [
        ("card.4111111111111111.", "card.{S}."),
        ("v2.4111111111111111!", "v2.{S}!"),
        ("(378282246310005).00", "({S}).00"),
        ("4111111111111111.00", "{S}.00"),
        ("4111111111111111.5555555555554444", "{S}.{S}"),
        ("4111 1111 1111 1111.378282246310005", "{S}.{S}"),
        ("1.4111 1111 1111 1111", "1.{S}"),
        ("1.3782-822463-10005", "1.{S}"),
        ("card number: 1.4111111111111111", "card number: 1.{S}"),
        ("card: 0.4111111111111111", "card: 0.{S}"),
        ("account number: 12345678.0", "account number: {S}.0"),
        ("0.900101-1234567", "0.{S}"),
        ("password=1998.9999999999997726", "password={S}"),
        (
            "1998.9999999999997726, 4111111111111111!",
            "1998.9999999999997726, {S}!",
        ),
        ("4111111111111112", "4111111111111112"),
    ] {
        assert_eq!(
            file_content(text, false),
            masked.replace("{S}", SECRET),
            "{text}"
        );
    }
}

#[test]
fn decoded_card_labels_take_precedence_over_a_decimal_point() {
    let text = r#"{"cardNumber":"0.4111111111111111","amount":0.4111111111111111}"#;
    let value = serde_json::from_str(text).unwrap();
    let masked = psys_masking::rules::captured_json(&value);
    assert_eq!(masked["cardNumber"], SECRET);
    assert_eq!(masked["amount"], value["amount"]);
}

#[test]
fn every_decimal_and_card_split_keeps_a_safe_prefix() {
    for (text, expected) in [
        ("1998.9999999999997726!", "1998.9999999999997726!"),
        ("0.4111111111111111E-2", "0.4111111111111111E-2"),
        (
            r#"{"cardNumber":0.4111111111111111}"#,
            r#"{"cardNumber":"{S}"}"#,
        ),
        ("1.4111 1111 1111 1111!", "1.{S}!"),
        ("1.3782-822463-10005!", "1.{S}!"),
        ("card.4111111111111111!", "card.{S}!"),
        (
            "1998.9999999999997726:4111111111111111!",
            "1998.9999999999997726:{S}!",
        ),
    ] {
        let expected = expected.replace("{S}", SECRET);
        for at in 0..=text.len() {
            let prefix = &text[..at];
            let ready = undecided_start(prefix);
            let visible = file_content(&prefix[..ready], false);
            assert!(expected.starts_with(&visible), "{prefix} emitted {visible}");
        }
        assert_eq!(file_content(text, false), expected);
    }
}

#[test]
fn the_record_and_model_text_policy_covers_captured_values() {
    for (label, value) in [
        ("Paid with ", "4111 1111 1111 1111"),
        ("account number: ", "98237065432"),
        ("ID ", "900101-1234567"),
        ("password=", "winter774"),
        ("API_KEY=", "spring882"),
    ] {
        let source = format!("{label}{value}");
        assert_eq!(file_content(&source, false), format!("{label}{SECRET}"));
        for n in 1..value.len() {
            assert!(undecided_start(&source[..label.len() + n]) <= label.len());
        }
    }
}

#[test]
fn decoded_json_is_checked_without_changing_ordinary_bytes() {
    for text in [
        r#"{"account_number":"98237065432"}"#,
        r#"{"pass\u0077ord": ["winter774"]}"#,
        r#"{"inner":"900101-\u0031234567"}"#,
    ] {
        assert_ne!(file_content(text, false), text);
    }
    let ordinary = r#"{ "model": "example-2026", "signature": "v1-exact" }"#;
    assert_eq!(file_content(ordinary, false), ordinary);
}

#[test]
fn model_text_uses_the_existing_url_and_control_character_rules() {
    for text in [
        "https://example.invalid/path?access_token=winter774",
        "https://reader:winter774@example.invalid/",
        "pass\0word: winter774",
        r#"{"Authorization": "Basic winter774"}"#,
    ] {
        assert!(!file_content(text, false).contains("winter774"));
    }
}

#[test]
fn every_account_field_is_masked_in_diagnostics_and_duplicate_keys() {
    for raw in [
        r#"Request failed: {"account_number":"98237065432"}"#,
        r#"Truncated: {"account_number":"98237065432"#,
        r#"Request failed: {"account_numbers":["98237065432"]}"#,
        r#"{"account_number":"98237065432","account_number":null}"#,
        r#"before {"account\u005fnumber":"98237065432","account_number":null} after"#,
    ] {
        let masked = file_content(raw, false);
        assert!(!masked.contains("98237"));
        assert!(masked.contains(SECRET));
    }
}
