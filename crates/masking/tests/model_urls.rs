// SPDX-License-Identifier: AGPL-3.0-only
use psys_masking::rules::{file_content, model_content, stored, url_credentials};

#[test]
fn a_regex_excluding_at_signs_keeps_its_character_class() {
    for source in [
        r#"pattern = r"ssh://([^@/\s]+)@mirror\.test""#,
        r#"{"matcher":"ftp://([^@\\s/]+)@node"}"#,
        r#"let matcher = r"https://[^@]+@cache";"#,
    ] {
        assert_eq!(model_content(source), source);
    }
}

#[test]
fn explicit_markers_stay_in_model_examples_only() {
    for source in [
        "fetch('https://[REDACTED]@mirror.test/release')",
        "endpoint = 'ssh://<your-service-token>@cache.test'",
        "open('custom://<TOKEN>@node.test')",
    ] {
        assert_eq!(model_content(source), source);
        for masked in [
            url_credentials(source),
            stored(source),
            file_content(source, false),
        ] {
            assert!(masked.contains("//***:***@"));
        }
    }
}

#[test]
fn literal_userinfo_is_still_private_inside_code() {
    for userinfo in [
        "jo",
        "buildbot",
        "jo:snow",
        "[REDACTED]:snow",
        "<your-service-token>:snow",
        "[buildbot]",
        "<xY3mP2qL>",
        "<your-xY3mP2qL-token>",
        "<your-cHqxKsDaFjLvRmUz-token>",
        "<your-abcdefghijklmnopqrstuvwxyz-token>",
        "<your-service-token>extra",
        "([^",
    ] {
        let source = format!("rx = r'https://{userinfo}@mirror.test'");
        assert_eq!(
            model_content(&source),
            "rx = r'https://***:***@mirror.test'"
        );
    }
}

#[test]
fn a_token_wrapped_as_an_example_still_disappears() {
    let token = ["ghp_", "aBCde3fgH45k"].concat();
    let source = format!("https://<your-{token}-token>@mirror.test/");
    assert_eq!(model_content(&source), "https://***:***@mirror.test/");
}

#[test]
fn examples_do_not_exempt_adjacent_credentials() {
    let source = "https://[REDACTED]@cache.test/?token=summer42 https://jo@mirror.test";
    assert_eq!(
        model_content(source),
        "https://[REDACTED]@cache.test/?token=*** https://***:***@mirror.test"
    );
}
