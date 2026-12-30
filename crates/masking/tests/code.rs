// SPDX-License-Identifier: AGPL-3.0-only
use psys_masking::{SECRET, file_content, model_content};
use serde_json::json;

fn in_code_and_arguments(source: &str) -> [String; 2] {
    [
        source.to_owned(),
        json!({"edits": [{"text": source}]}).to_string(),
    ]
}

#[test]
fn complete_references_survive_both_scans() {
    for source in [
        "item.LookupKey = table.LookupKeys[0]",
        "opts.Password = cfg.Password",
        "token = a.b[0]",
        "api_key = obj.api_key",
        "Password: settings.Cache.Password,",
        "const token = this.currentToken;",
        "token = f(x)",
        "token = get_token(ctx)",
        "password = credentials.read()",
        "token = source.replace(convert, token)",
        r#"token = os.environ["TOKEN"]"#,
        "token = os.environ['API_KEY']",
        "token = $TOKEN",
        "api_key = ${SECRET_KEY}",
        "token: str = get_token()",
        "def read(token: str, password: str):",
        "next_token = pos + 1",
        "token = cfg.token\npassword = cfg.password\n",
    ] {
        for text in in_code_and_arguments(source) {
            assert_eq!(model_content(&text), text, "{source}");
        }
    }
}

#[test]
fn syntax_and_public_keys_in_source_are_not_credentials() {
    for source in [
        "const key = 'pendingItemCountTotal';",
        r#"values := []Item{{Key: "example2"}, {Key: "Example1"}}"#,
        r"git grep 'labels:|\.lookupKey =' -- src; git grep 'other' src",
        r"token = ',' if split else r'\,'",
        r"token = pattern.sub(r'\\\1', token) if ready else (",
        r"token = re.sub(r'\\.|(+$)', escape, token)",
        "headers = {'Upgrade':'websocket', 'Sec-WebSocket-Key':'MDEyMzQ1Njc4OWFiY2RlZg=='}",
    ] {
        for text in in_code_and_arguments(source) {
            assert_eq!(model_content(&text), text, "{source}");
        }
    }
}

#[test]
fn code_does_not_hide_literal_credentials_from_the_scanner() {
    for (source, private) in [
        (r#"cfg.Password = "actualSecret123!""#, "actualSecret123"),
        ("send(api_key='unpublishedValue')", "unpublishedValue"),
        ("token = 'real_secret_value_here'", "real_secret_value_here"),
        ("password: myRealSecret123", "myRealSecret123"),
        ("password: alpha.beta.gamma", "alpha.beta.gamma"),
        ("token = cfg.password123!", "password123"),
        ("token = cfg.password!suffix", "suffix"),
        ("token = get_token('sensitiveValue')", "sensitiveValue"),
        (r#"password = wrap(ctx, "hiddenValue!")"#, "hiddenValue"),
        ("token = f(x) + 'hiddenValue'", "hiddenValue"),
        ("token = ${TOKEN:-privateDefault}", "privateDefault"),
        ("password: 'cfg.Password'", "cfg.Password"),
        (r#"{"token":"obj.api_key"}"#, "obj.api_key"),
        ("export TOKEN=cfg.password", "cfg.password"),
        ("otp: 482910", "482910"),
        ("const key = 'kJ8x2LpQ9zWm';", "kJ8x2LpQ9zWm"),
        (r"cfg.pass\u0077ord = 'privateValue'", "privateValue"),
        (r"{'pass\x77ord': 'secretValue'}", "secretValue"),
        (r#"{"pass\u0077ord":"secretValue"}"#, "secretValue"),
        ("token = cfg.token; password = 'otherSecret'", "otherSecret"),
        ("api_key = get_token(ctx); password = short", "short"),
    ] {
        for text in in_code_and_arguments(source) {
            let masked = model_content(&text);
            assert!(!masked.contains(private), "{masked}");
        }
    }
}

#[test]
fn provider_tokens_still_match_inside_expressions() {
    for (start, prefix, end) in [
        ("export TOKEN=", "ghp_", ""),
        ("send(api_key='", "sk_live_", "')"),
        ("f(\"", "sk-live-", "\")"),
    ] {
        let body = "aB3x".repeat(10);
        for text in in_code_and_arguments(&format!("{start}{prefix}{body}{end}")) {
            assert!(!model_content(&text).contains(&body));
        }
    }
    assert_eq!(
        file_content("password: cfg.Password", false),
        format!("password: {SECRET}")
    );
    assert_eq!(
        file_content("TOKEN=get_token()", true),
        format!("TOKEN={SECRET}")
    );
}
