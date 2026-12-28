// SPDX-License-Identifier: MIT
use psyche_masking::{SECRET, file_content, undecided_start};

#[test]
fn a_decimal_fraction_is_not_a_payment_card() {
    let text = "1998.9999999999997726";
    assert_eq!(file_content(text, false), text);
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
