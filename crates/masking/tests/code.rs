// SPDX-License-Identifier: AGPL-3.0-only
use psys_masking::rules::{SECRET, file_content, model_content};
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
        "opts := Config{Password: cfg.Password, Mode: mode}",
        "const token = this.currentToken;",
        "const token = get_token(ctx);\n    `separate statement`;",
        "token = f(x)",
        "token = get_token(ctx)",
        "password = credentials.read()",
        "token = source.replace(convert, token)",
        r#"token = os.environ["TOKEN"]"#,
        "token = os.environ['API_KEY']",
        "token = $TOKEN",
        "var token = $TOKEN\nnext = 1",
        "token = get_token(ctx) // load the token",
        "api_key = ${SECRET_KEY}",
        "token: str = get_token()",
        "token = ${API_KEY}\nnext = 1",
        "send(token=get_token(ctx))",
        "send(mode, token=get_token(ctx), timeout=2)",
        "let password = cfg.password # local setting",
        "def read(token: str, password: str):",
        "next_token = pos + 1",
        "let token = cfg.token\nlet password = cfg.password\n",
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
        "token = ',' if split else r'\\,'\nnext()",
        r"token = ',' if split else r'\,'; next()",
        r"token = pattern.sub(r'\\\1', token) if ready else (
             pattern.sub(convert, token)
         )",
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
        ("password = cfg.password#private", "private"),
        ("password = cfg.password)private", "private"),
        ("password = get_token(x)private", "private"),
        ("password = get_token()!private", "private"),
        ("password = get_token()#private", "private"),
        ("token = get_token('sensitiveValue')", "sensitiveValue"),
        (r#"password = wrap(ctx, "hiddenValue!")"#, "hiddenValue"),
        ("token = a.token + 'hiddenValue'", "hiddenValue"),
        ("token = f(x) if ok else ('hiddenValue')", "hiddenValue"),
        ("token = f(x) + 'hiddenValue'", "hiddenValue"),
        ("token = ${TOKEN:-privateDefault}", "privateDefault"),
        ("password: 'cfg.Password'", "cfg.Password"),
        (r#"{"token":"obj.api_key"}"#, "obj.api_key"),
        ("export TOKEN=cfg.password", "cfg.password"),
        ("otp: 482910", "482910"),
        ("password: str = 'actualSecret123!'", "actualSecret123"),
        ("token = cfg.token or 'actualSecret123!'", "actualSecret123"),
        ("token = cfg.token || 'actualSecret123!'", "actualSecret123"),
        (
            "token = get_token(ctx) or 'actualSecret123!'",
            "actualSecret123",
        ),
        ("cfg.password = 'cfg.password'", "cfg.password'"),
        (
            "password = os.environ.get('TOKEN', 'secretDefault')",
            "secretDefault",
        ),
        ("password = f('hidden') + 'otherSecret'", "otherSecret"),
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

#[test]
fn a_sensitive_call_cannot_cut_off_other_tool_fields() {
    let input = json!({"code": r#"token = f(ctx, "hidden")"#, "path":"public.rs", "password":"otherSecret"});
    let masked = model_content(&input.to_string());
    assert!(
        !masked.contains("hidden") && !masked.contains("otherSecret"),
        "{masked}"
    );
    let output: serde_json::Value = serde_json::from_str(&masked).unwrap();
    assert_eq!(output["path"], "public.rs");
}

#[test]
fn a_call_inside_a_json_diagnostic_keeps_the_surrounding_text() {
    for source in [
        "token = f('privateValue')",
        r#"token = f("privateValue")"#,
        "token = f(ctx, 'privateValue'",
        "token = f('privateValue')#privateSuffix",
    ] {
        let input = json!({"code": source, "path": "public.rs"});
        let masked = model_content(&format!("before {input} after"));
        let expected = json!({"code": SECRET, "path": "public.rs"});
        assert_eq!(masked, format!("before {expected} after"));
    }
}

#[test]
fn configuration_values_do_not_inherit_source_syntax() {
    for (text, secret) in [
        ("db:\n  password: Winter[42]\n", "Winter[42]"),
        ("password: Correct(horse)", "Correct(horse)"),
        ("DB_PASSWORD=summer.password\nPORT=5432", "summer.password"),
        ("env DB_PASSWORD=Winter.password", "Winter.password"),
        ("DB_PASSWORD = summer.password", "summer.password"),
        ("password = summer.password", "summer.password"),
        (
            "DB_USER=bob, DB_PASSWORD=summer.password",
            "summer.password",
        ),
        ("host=db, password=Winter(abc), port=1", "Winter(abc)"),
        ("[db]\npassword = correct(horse)", "correct(horse)"),
        ("db_password = summer.db_password", "summer.db_password"),
        ("password = summer.Password", "summer.Password"),
        ("password = winter + 42", "winter"),
        (
            "spring.datasource.password=correct(horse)",
            "correct(horse)",
        ),
        ("password = cfg.password # local setting", "cfg.password"),
        ("cfg.password = settings.password", "settings.password"),
        ("[db]\npassword = summer.password", "summer.password"),
        ("DB_PASSWORD = Correct(horse)", "Correct(horse)"),
        ("DB_PASSWORD = Winter[42]", "Winter[42]"),
        ("password = Winter[42]", "Winter[42]"),
        ("password = Correct(horse)", "Correct(horse)"),
        ("db.password = summer.password", "summer.password"),
        (
            "DB_PASSWORD=summer.password; export DB_PASSWORD",
            "summer.password",
        ),
        (
            "const token = get_token(ctx)\n    && 'privateValue';",
            "privateValue",
        ),
        (
            "const token = cfg.token\n    && 'privateValue';",
            "privateValue",
        ),
        ("declare -x TOKEN=cfg.password", "cfg.password"),
        ("export OTHER=1 DB_TOKEN=cfg.password", "cfg.password"),
        ("password = f(x)\n  or 'hiddenValue'", "hiddenValue"),
        ("password = f(x)\n  .concat('hiddenValue')", "hiddenValue"),
        ("token = cfg.token\n    + 'hiddenValue'", "hiddenValue"),
    ] {
        for input in in_code_and_arguments(text) {
            let masked = model_content(&input);
            assert!(!masked.contains(secret), "{masked}");
        }
    }
}

#[test]
fn a_reference_can_still_gain_a_literal_on_the_next_line() {
    for source in [
        r"token = ',' if split else r'\,' + 'hidden'",
        r"token = ',' if split else r'\,' or 'hidden'",
        r"token = ',' if split else r'\,', 'hidden'",
        r"token = ',' if split else 'hidden'",
        "const token = get_token(ctx)\n    `hidden`;",
        "const token = get_token(ctx) // load\n    `hidden`;",
        "const token = cfg.token\n    `prefix ${name} hidden`;",
        "const token = cfg.token`prefix hidden`;",
        "const token = tag\n   `prefix hidden`;",
        "const token = a.b[0]\n   `prefix hidden`;",
        "const password = check()\n ? 'hidden' : fallback;\n",
        "token = lookup(ctx)\n    or 'hidden'\n",
        "password = cfg.password\n   + 'hidden';",
        "const token = get_token(ctx)\n    && 'hidden';",
        "const token = get_token(ctx) // load\n    && 'hidden';",
        "const token = get_token(ctx) /* load */\n    && 'hidden';",
        "const token = get_token(ctx) // load\n  // fallback\n    && 'hidden';",
        "this.password = password\n    + 'hidden';",
        "this.password = password\n    .concat('hidden');",
        "this.password = password // load\n    && 'hidden';",
        "let token: string = null\n    || 'hidden';",
        "token = $TOKEN\n    + 'hidden';",
        "token = ${TOKEN}\n    + 'hidden';",
        "token = resolve(\nctx, 'hidden')\n",
    ] {
        let expected = model_content(source);
        assert!(!expected.contains("hidden"), "{expected}");
        for (i, _) in source.char_indices() {
            let prefix = &source[..i];
            let ready = psys_masking::rules::undecided_start(prefix);
            let emitted = model_content(&prefix[..ready]);
            assert!(
                expected.starts_with(&emitted),
                "{prefix:?} emitted {emitted:?}"
            );
        }
    }
}

#[test]
fn source_references_in_arguments_and_dictionaries_remain_usable() {
    for source in [
        "x = {'password': get_password(), 'n': 2}",
        r#"cfg = {"token": session.get_token()}"#,
        "x = {'password': os.getenv(name)}",
        "f(token=token)",
        "f(token=None)",
        "f(password=password, x=1)",
        "Client(api_key=api_key)",
        "self.token = token",
        "this.password = password\nnext()",
        "this.password = password;\nnext()",
        "let token: string = null\nnext()",
        "self.password = settings.password",
        "token: str = cfg.token",
        "TOKEN=$(get_token)",
        "TOKEN=$1",
        "f(token=$TOKEN)",
        "token=$TOKEN/x",
        "token = $this->token;",
        r#"def f(token: str = ""):"#,
    ] {
        for text in in_code_and_arguments(source) {
            assert_eq!(model_content(&text), text, "{source}");
        }
    }
}

#[test]
fn double_quoted_defaults_and_fallbacks_keep_siblings_parseable() {
    for source in [
        r"token = ',' if split else r'\,' + 'privateValue'",
        r"token = ',' if split else r'\,' or 'privateValue'",
        r"token = ',' if split else r'\,', 'privateValue'",
        r"token = ',' if split else 'privateValue'",
        "const token = get_token(ctx)\n    `privateValue`;",
        "const token = get_token(ctx) // load\n    `privateValue`;",
        "const token = cfg.token\n    `prefix ${name} privateValue`;",
        "const token = cfg.token`prefix privateValue`;",
        "const token = tag\n   `prefix privateValue`;",
        "const token = a.b[0]\n   `prefix privateValue`;",
        r#"def f(password: str = "privateValue"):"#,
        r#"const token = f(ctx, "privateValue")"#,
        "token = get_token(ctx), 'privateValue'",
        "this.password = password\n    + 'privateValue';",
        "this.password = password\n    .concat('privateValue');",
        "let token: string = null\n    || 'privateValue';",
        "token = $TOKEN\n    + 'privateValue';",
        "token = ${TOKEN}\n    + 'privateValue';",
        "token = get_token(ctx), other, 'privateValue';",
        "token = obj.api_key, 'privateValue'",
        "token = get_token(ctx) // load\n  && 'privateValue';",
        r#"const token = cfg.token or "privateValue""#,
        r#"let password: &str = "privateValue";"#,
        r#"token = cfg.token if ok else "privateValue""#,
        r#"token = os.environ["TOKEN"] or "privateValue""#,
        r#"let token: String = "privateValue";"#,
        r#"const password: string = "privateValue";"#,
        r#"let pass\u0077ord = "privateValue";"#,
        r#"x = {'password': load("privateValue")}"#,
    ] {
        let masked = model_content(source);
        assert!(!masked.contains("privateValue"), "{masked}");
        let text = json!({"text":source, "path":"file.rs"}).to_string();
        let masked = model_content(&text);
        let parsed: serde_json::Value =
            serde_json::from_str(&masked).unwrap_or_else(|e| panic!("{masked}: {e}"));
        assert_eq!(parsed["path"], "file.rs");
        assert!(!masked.contains("privateValue"), "{masked}");
    }
}

#[test]
fn prefixed_defaults_keep_json_and_siblings_intact() {
    for value in [
        r#"f"privateValue""#,
        r#"b"privateValue""#,
        r#"("privateValue")"#,
        r#"Token::from("privateValue")"#,
    ] {
        let source = format!("password: str = {value}");
        assert!(!model_content(&source).contains("privateValue"));
        let input = json!({"text": source, "path": "kept.rs"}).to_string();
        let masked = model_content(&input);
        let parsed: serde_json::Value = serde_json::from_str(&masked).unwrap();
        assert!(!masked.contains("privateValue"));
        assert_eq!(parsed["path"], "kept.rs");
    }
}

#[test]
fn an_unquoted_flow_mapping_is_not_a_dictionary_of_calls() {
    for secret in ["Winter(abc)", "Winter[42]", "Winter.token"] {
        for text in [
            format!("{{user: bob, password: {secret}}}"),
            format!("{{DB_PASSWORD: {secret}, user: bob}}"),
            format!("{{Password: {secret}, user: bob}}"),
            format!("env: {{API_KEY: {secret}, PORT: 5432}}"),
            format!("{{password: {secret}, user: bob}}"),
        ] {
            assert!(!model_content(&text).contains(secret));
        }
    }
}

#[test]
fn forwarded_and_typed_values_are_not_secret_literals() {
    for source in [
        "f(token=True)",
        "f(token=user_token)",
        "f(token=TOKEN)",
        "f(token=self.x)",
        "f(password=pw)",
        r#"f(token=data["token"])"#,
        "password: str = None",
        r#"token: str = data.get("token")"#,
        "sort(key=itemgetter(0), reverse=True)",
        "to_text(with_password=True)",
        "client_secret: str = None",
        r#"Client(token=os.getenv("TOKEN"))"#,
        r#"{"token": data.get("token")}"#,
        r#"password: bytes = b"""#,
    ] {
        for text in in_code_and_arguments(source) {
            assert_eq!(model_content(&text), text, "{source}");
        }
    }
}

#[test]
fn shell_and_template_references_are_not_passwords() {
    for source in [
        "TOKEN=$(cat file)",
        "TOKEN=$HOME/.token",
        "TOKEN=${1}",
        "TOKEN=${1:-}",
        "TOKEN=$@",
        "TOKEN=${{ secrets.TOKEN }}",
        "docker run -e TOKEN=${{ github.token }} img",
        "token = ${{ secrets.API_KEY }}",
        "token=$env:TOKEN",
        r#"PASSWORD="$(openssl rand -hex 16)""#,
        r#"password: "${{ secrets.DB }}""#,
        r#"token: "${env.TOKEN}""#,
    ] {
        assert_eq!(model_content(source), source);
        assert_eq!(file_content(source, true), source);
    }
}
