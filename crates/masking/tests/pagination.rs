// SPDX-License-Identifier: AGPL-3.0-only
use psys_masking::rules::{
    SECRET, captured, captured_json, marker_len, model_content, stored_json, undecided_start,
};
use serde_json::json;

#[test]
fn ordinary_cursors_survive_text_and_decoded_arguments() {
    for name in "pageToken nextPageToken prevPageToken previousPageToken continuationToken
                 cursorToken syncToken scrollToken resumeToken paginationToken page_token
                 next_page_token prev_page_token previous_page_token continuation_token
                 cursor_token sync_token scroll_token resume_token pagination_token
                 NEXT-PAGE-TOKEN PaGe-ToKeN"
        .split_ascii_whitespace()
    {
        let args = json!({name: "CAEQARgB"});
        assert_eq!(captured_json(&args), args);
        assert_eq!(stored_json(&args), args);
        let text = args.to_string();
        assert_eq!(model_content(&text), text);
        assert_eq!(captured(&text), text);
    }
    for text in [
        r#"{"pageToken": "1"}"#,
        r#"{"token":{"pageToken":""}}"#,
        r#"{"token":{"pageToken":"$CURSOR"}}"#,
        r#"{"nextPageToken": "first"}"#,
        r#"{"continuation_token": "eyJvZmZzZXQiOjIwfQ"}"#,
        "next_page_token=abc123def",
        "PAGE_TOKEN=CAEQARgB==",
        "cursor_token=abc&limit=10",
        "pageToken=CAEQ%2BARgB%3D&limit=10",
        "https://example.org/items?nextPageToken=first&limit=10",
        r#"{"nextPageToken":"Y3Vyc29yOjIwPQ==","items":[1,2]}"#,
    ] {
        assert_eq!(model_content(text), text);
        assert_eq!(captured(text), text);
    }
}

#[test]
fn credential_labels_and_secret_ancestors_still_hide_values() {
    for name in "token api_token apiToken access_token accessToken auth_token authToken
                 refresh_token refreshToken session_token sessionToken id_token idToken
                 csrf_token secret_token bot_token oauth_token bearer pat jwt authPageToken
                 password_page_token page.token page_access_token page__token"
        .split_ascii_whitespace()
    {
        let args = json!({name: "private123"});
        let expected = json!({name: SECRET});
        assert_eq!(captured_json(&args), expected);
        assert_eq!(model_content(&args.to_string()), expected.to_string());
    }
    let nested = json!({"secret": {"pageToken": "first"}});
    let masked = json!({"secret": {"pageToken": SECRET}});
    assert_eq!(stored_json(&nested), masked);
    assert_eq!(captured_json(&nested), masked);
    let args = json!({"token": {"pageToken": "private123"}, "pageToken": "first"});
    let expected = json!({"token": {"pageToken": SECRET}, "pageToken": "first"});
    assert_eq!(captured_json(&args), expected);
    assert_eq!(captured(&args.to_string()), expected.to_string());
    for text in [
        "password:\n  pageToken: private123",
        r#"config.token = {pageToken: "private123"}"#,
    ] {
        assert!(!model_content(text).contains("private123"));
        assert!(!captured(text).contains("private123"));
    }
    assert_eq!(
        model_content("page_token=abc&access_token=private123"),
        format!("page_token=abc&access_token={SECRET}")
    );
}

#[test]
fn pagination_fields_still_scan_the_value() {
    for key in [
        ["sk-", "live-abcdefghij"].concat(),
        ["sk-", "ant-api03-abcdefghij"].concat(),
        ["ghp_", "abcdefghij12345"].concat(),
        ["AKIA", "1234567890ABCDEF"].concat(),
        [
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
            ".eyJzdWIiOiIxMjM0NTY3ODkwIn0.",
            "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c",
        ]
        .concat(),
    ] {
        let args = json!({"pageToken": key});
        let masked = model_content(&key);
        assert!(!masked.is_empty() && marker_len(&masked) == masked.len());
        let expected = json!({"pageToken": masked});
        assert_eq!(model_content(&args.to_string()), expected.to_string());
        assert_eq!(captured_json(&args), expected);
    }
    let escaped = r#"{"pageToken":"ghp\u005fabcdefghij12345","limit":10}"#;
    let expected = json!({"pageToken": SECRET, "limit": 10}).to_string();
    assert_eq!(model_content(escaped), expected);
    assert_eq!(captured(escaped), expected);
    for text in [
        r#"{'pageToken': 'ghp\u005fabcdefghij12345'}"#,
        r#"pageToken: "ghp\x5fabcdefghij12345""#,
        r#"{"pageToken":"ghp\u005fabcdefghij12345"#,
        r#"pageToken: 'ghp\x5fabcdefghij12345"#,
    ] {
        assert!(!model_content(text).contains("abcdefghij"));
        assert!(!captured(text).contains("abcdefghij"));
    }
    for (value, private) in [
        ("https://user:private123@example.org/items", "private123"),
        (
            concat!(
                "-----BEGIN ",
                "PRIVATE KEY-----\nfixture\n-----END PRIVATE KEY-----"
            ),
            "fixture",
        ),
    ] {
        let args = json!({"pageToken": value});
        assert!(!captured_json(&args).to_string().contains(private));
        assert!(!model_content(&args.to_string()).contains(private));
    }
}

#[test]
fn splitting_pagination_arguments_never_releases_a_partial_key() {
    let key = ["ghp_", "abcdefghij12345"].concat();
    let text = json!({"pageToken": "first", "cursorToken": key}).to_string();
    let expected = json!({"pageToken": "first", "cursorToken": "«redacted:ghp_…»"}).to_string();
    for (text, expected) in [
        (text, expected),
        {
            let code = "const token = await list({ pageToken: cursor });\nreturn items;\n";
            (code.to_owned(), model_content(code))
        },
        (
            r#"pageToken="ghp\u005fabcdefghij12345""#.to_owned(),
            format!(r#"pageToken="{SECRET}""#),
        ),
    ] {
        assert_eq!(model_content(&text), expected);
        for (i, _) in text.char_indices() {
            let prefix = &text[..i];
            let emitted = model_content(&prefix[..undecided_start(prefix)]);
            assert!(expected.starts_with(&emitted), "split at {i}");
        }
    }
}

#[test]
fn form_encoding_does_not_hide_credentials_in_cursors() {
    for value in [
        "https%3A%2F%2Fuser%3Aprivate123%40example.org",
        "https%3A%2F%2Fuser%3Aprivate%2B123%40example.org",
        "-----BEGIN+PRIVATE+KEY-----%0Afixture%0A-----END+PRIVATE+KEY-----",
        "ghp%5fabcdefghij12345",
        "ghp%255fabcdefghij12345",
        "https%253A%252F%252Fuser%253Aprivate123%2540example.org",
    ] {
        let args = json!({"pageToken": value});
        let expected = json!({"pageToken": SECRET});
        assert_eq!(captured_json(&args), expected);
        assert_eq!(stored_json(&args), expected);
        for prefix in ["", "https://example.org/?"] {
            let input = format!("{prefix}pageToken={value}&limit=10");
            for masked in [model_content(&input), captured(&input)] {
                assert!(!masked.contains(value));
                assert!(masked.ends_with("&limit=10"));
            }
        }
    }
}

#[test]
fn escaped_percent_signs_keep_cursor_context_in_text() {
    for text in [
        r#"args: {"pageToken":"ghp\u00255fabcdefghij12345"}"#,
        r#"nextPageToken="ghp\u0025255fabcdefghij12345""#,
    ] {
        for masked in [captured(text), model_content(text)] {
            assert!(masked.contains(SECRET) && !masked.contains("abcdefghij"));
        }
    }
    let safe = r#"args: {"pageToken":"CAEQ\u0025253D"}"#;
    assert_eq!(model_content(safe), safe);
    assert_eq!(captured(safe), safe);
}

#[test]
fn cursor_names_bind_values_on_the_next_line() {
    for (label, value) in [
        ("pageToken\n", r#"="ghp\u005fabcdefghij12345""#),
        ("\"next_page_token\"\r\n", r#": "ghp%5fabcdefghij12345""#),
    ] {
        assert!(psys_masking::rules::continues_line(label));
        let text = format!("{label}{value}");
        assert!(!model_content(&text).contains("abcdefghij"));
    }
}
