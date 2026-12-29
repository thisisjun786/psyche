// SPDX-License-Identifier: AGPL-3.0-only
use psyche_record::{StreamingMasker, mask_answer};
use psyche_types::{Answer, Block, Stop};

fn stored(input: &str, hidden: &[String]) -> String {
    let answer = Answer {
        blocks: vec![Block::Text(input.into())],
        end: Some(Stop::Done),
        native_stop: None,
    };
    let (answer, _) = mask_answer(&answer, hidden).unwrap();
    let Block::Text(text) = &answer.blocks[0] else {
        panic!("text")
    };
    text.clone()
}

fn compare(input: &str, hidden: &[String], pieces: &[&str]) {
    let want = stored(input, hidden);
    let mut stream = StreamingMasker::model(hidden.to_vec());
    let mut out = String::new();
    for piece in pieces {
        out.push_str(&stream.push(piece));
        assert!(
            want.starts_with(&out),
            "input {input:?}, piece {piece:?}, emitted {out:?}, wanted {want:?}"
        );
    }
    out.push_str(&stream.finish());
    assert_eq!(out, want, "{input:?}");
}

#[test]
fn a_condition_can_finish_on_the_line_before_its_branches() {
    for condition in [
        "{}",
        "mode === 'on'",
        "mode === \"on\"",
        "`ready`",
        "!\nready",
        "flags[0][1]",
        "mode\n === 'on'",
        "a *\n b",
        "/x/.test(value)",
    ] {
        let input =
            format!("const password = {condition}\n ? {{'input-otp': '^1.2.4'}}\n : {{}};\n");
        assert!(!stored(&input, &[]).contains("^1.2.4"), "{input}");
        compare(
            &input,
            &[],
            &input.split_inclusive('\n').collect::<Vec<_>>(),
        );
    }
}

#[test]
fn package_versions_keep_their_section_at_every_split() {
    for input in [
        "const password = enabled\n ? {'input-otp': '^1.2.4'}\n : {};\n",
        "const password = check()\n ? {'input-otp': '^1.2.4'}\n : {};\n",
        "const password = enabled ?\n {'input-otp': '^1.2.4'}\n : {'input-otp': '^1.2.4'};\n",
        "config['password']\n = {\n 'input-otp': '^1.2.4'\n};\n",
        "const config = {pass\\u0077ord\n : {'input-otp': '^1.2.4'}, dependencies: {'input-otp': '^2.3.4'}};\n",
        "config.pass\\u{77}ord['note']\n = {\n 'input-otp': '^1.2.4'\n};\n",
        "const config = {['password']:\n  {'input-otp': '^1.2.4'}\n};\n",
        "password = {'note': r'}',\n 'input-otp': '^1.2.4'}\ndependencies = {'input-otp': '^2.3.4'}\n",
        "password = {'note': f\"{lookup[\"}\"]}\",\n 'input-otp': '^1.2.4'}\ndependencies = {'input-otp': '^2.3.4'}\n",
        "[password]\ninput-otp = '^1.2.4'\n",
        "[password]\nnote = 'ok'\ninput-otp = '^1.2.4'\n[dependencies]\ninput-otp = '^2.3.4'\n",
        "password:\n  note: ok\n  input-otp: '^1.2.4'\ndependencies:\n  input-otp: '^2.3.4'\n",
        "password:\n-\n  input-otp: '^1.2.4'\ndependencies:\n-\n  input-otp: '^2.3.4'\n",
        "!!str &key password:\n  input-otp: '^1.2.4'\n!!str dependencies:\n  input-otp: '^2.3.4'\n",
        "? password # private\n# note\n:\n  input-otp: '^1.2.4'\n? dependencies\n:\n  input-otp: '^2.3.4'\n",
        "?\n  password\n:\n  input-otp: '^1.2.4'\n?\n  dependencies\n:\n  input-otp: '^2.3.4'\n",
        "password: {\n  note: {},\n  \"input-\\u006ftp\": \"^1.2.4\"\n}\n",
        "password: {\n  note: {},\n  'input-otp': '^1.2.4'\n}\n",
        "password: {note: R's '}',\n 'input-otp': '^1.2.4'}\ndependencies: {'input-otp': '^2.3.4'}\n",
        "password = '''\nexample\ninput-otp = '^1.2.4'\n'''\n",
    ] {
        let want = stored(input, &[]);
        assert!(!want.contains("^1.2.4"), "{want}");
        assert_eq!(want.contains("^2.3.4"), input.contains("^2.3.4"));
        let mut chars = Vec::new();
        for (at, ch) in input.char_indices() {
            compare(input, &[], &[&input[..at], &input[at..]]);
            chars.push(&input[at..at + ch.len_utf8()]);
        }
        compare(input, &[], &chars);
        compare(input, &[], &input.split_inclusive('\n').collect::<Vec<_>>());
    }
}

#[test]
fn verification_values_never_appear_before_the_writer_masks_them() {
    let hidden = ["violet meadow", "pa&ss", "🦀한"].map(String::from);
    let cases = [
        (
            7237,
            r"verification code is a1B2c3D4e5F6g7H8i9J0passwordsk-x12AbCd34EF56ghI78jkl\u00\u00",
        ),
        (
            12123,
            r"인증 코드: pa\u0026ssverification code is ordinary words go on verification code is passwordsk-x12AbCd34EF56ghI78jkl meadow",
        ),
        (
            25046,
            "passwordAuthorization: Bearer \"password: sk-x12AbCd34EF56ghI78jklverification code is verification code is \n1234567890abcdef",
        ),
        (14242, r"비밀번호는 : '\u00"),
        (28853, "password=\"\n{\"id\":3}"),
    ];
    for (_seed, input) in cases {
        let mut chars = vec![];
        for (at, ch) in input.char_indices() {
            compare(input, &hidden, &[&input[..at], &input[at..]]);
            chars.push(&input[at..at + ch.len_utf8()]);
        }
        compare(input, &hidden, &chars);
    }
}

#[test]
fn yaml_and_korean_fields_stay_decidable_across_every_split() {
    for input in [
        "password: !!str summer\n",
        "token: &login abc123\r\n",
        "password: !!str &pw summer\n",
        "password: &pw\n  \"summer\"\n",
        "\"password\":\u{a0}!!str &pw\r\n  \"summer\"\n",
        "password: !<tag:example.org:str>\n  \"summer\"\n",
        "\"password\":\n  !<tag:yaml.org,2002:str>\n  \"summer\"\n",
        "\"password\":\n  !!str\n  \"summer\"\n",
        "\"password\": &K\n  \"summer\"\n",
        "1|\"password\":\n2|&pw\n  \"summer\"\n",
        "\"password\": !\n  \"summer\"\n",
        "\"password\": &pw\n2|!!str\n  \"summer\"\n",
        "key: !!str a1BC23delta\n",
        "token: &pw one more word\n",
        "fn f(token: &mut String, key: &dyn Name) {}\n",
        "password: !secret name\n",
        "비밀 번호: !secret name\n",
        "password: !Ref &pw Name\n",
        "비밀번호: !hunter2 입니다\n",
        "비밀번호: /summer\n",
        "개인 키: summer\n",
        "로그인 코드: 483921\n",
        "로그인\n코드: 483921\n",
        "개인\n키: summer\n",
        "액세스\n키: summer\n",
        "자격\n증명: abc123xyz\n",
        "개인 키 PEM 파일\n",
        "액세스 키 ID를 입력하세요\n",
        "비밀번호: summer…\n",
        "비밀번호: !!str summer…\n",
        "비밀번호: !!str summer # comment\n",
        "비밀번호: !!str verification code is 000000!\n",
        "password: !!str verification code is 000000!\n",
        "password: !!str summer in prose\n",
        "로그인 코드: !!int 483921입니다.\n",
        "비밀번호: &login summer in prose\n",
        "비밀번호: &login summer…\n",
        "password=demo,rest&x=1",
        "token: \"access\" 회원 이름: \"kim\"",
        "token: \"access\" member name: \"kim\"",
        "token: \"access\" 오류 code: 401",
    ] {
        let mut chars = vec![];
        for (at, ch) in input.char_indices() {
            compare(input, &[], &[&input[..at], &input[at..]]);
            chars.push(&input[at..at + ch.len_utf8()]);
        }
        compare(input, &[], &chars);
    }
}

#[test]
fn a_split_key_pair_in_a_tagged_field_has_no_visible_tail() {
    for lead in ["key: !!str ", "키: &login ", "비밀번호: !!str &login "] {
        for prefix in ["ASIA", "AKIA", "ghp_"] {
            let input = format!("{lead}{prefix}{}:test-tail\n", "A1".repeat(8));
            assert_eq!(stored(&input, &[]), format!("{lead}«redacted-secret»\n"));
            for (at, _) in input.char_indices() {
                compare(&input, &[], &[&input[..at], &input[at..]]);
            }
        }
    }
}

#[test]
fn a_masked_newline_cannot_separate_touching_hidden_values() {
    let hidden = ["first\n", "second"].map(String::from);
    compare("first\nsecond!", &hidden, &["first\n", "second!"]);
}

#[test]
fn long_structured_streams_keep_the_writer_prefix_across_lines() {
    let hidden = ["https://gateway.invalid/v1", "violet meadow", "🦀한"].map(String::from);
    for block in [
        "```rust\nlet names: &[&str] = &[\"one\", \"two\"];\nprintln!(\"{}\\n\", names[0]);\n```\n",
        "key: ordinary words\npassword=\"open\ncontinuation\"\n{\"token\":\"abcdef123456\"}\n",
        "확인하는 중입니다.\n인증 코드: 123456입니다\n비밀번호는 : 'hunter2'\n한글 🦀한\n",
        "before violet\n\tmeadow\nhttps://gateway.invalid/v1\nverification code is \n123456\n",
        "Authorization:\nBearer a1B2c3D4e5F6g7H8i9J0\n\"password\":\n\"hunter2\"\nend.\n",
    ] {
        let input = block.repeat(8192usize.div_ceil(block.len()));
        let want = stored(&input, &hidden);
        let mut stream = StreamingMasker::new(hidden.to_vec());
        let mut at = 0;
        let mut shown = 0;
        while at < input.len() {
            let end = input.floor_char_boundary((at + 4).min(input.len()));
            let delta = stream.push(&input[at..end]);
            assert!(
                want[shown..].starts_with(&delta),
                "block {block:?}, offset {end}, delta {delta:?}"
            );
            shown += delta.len();
            at = end;
        }
        assert_eq!(stream.finish(), want[shown..]);
    }
}

#[test]
fn gated_reader_gets_each_decided_delta() {
    let mut stream = StreamingMasker::new(vec![]);
    assert_eq!(stream.push("reply "), "reply ");
    assert_eq!(stream.push("1"), "1");
    assert_eq!(stream.finish(), "");
    let mut stream = StreamingMasker::new(vec!["violet meadow".into()]);
    let safe = "ordinary words! ".repeat(4096);
    assert_eq!(stream.push(&format!("{safe}vio")), safe);
    assert_eq!(stream.finish(), "vio");
    let mut stream = StreamingMasker::new(vec![]);
    assert_eq!(
        stream.push("https://example.org/path/"),
        "https://example.org/path/"
    );
    assert_eq!(stream.finish(), "");
}

#[test]
fn standalone_punctuation_does_not_join_the_next_line() {
    for heading in ["", "Résumé : "] {
        let line = format!("{heading}{}Bravo\u{202f}!\n", "Bonjour. ".repeat(60));
        let mut stream = StreamingMasker::new(vec![]);
        assert_eq!(stream.push(&line), line);
        assert_eq!(stream.push("OK.\n"), "OK.\n");
        assert_eq!(stream.finish(), "");
    }
}

#[test]
fn long_decided_lines_keep_streaming_across_short_deltas() {
    for hidden in [vec![], vec!["violet meadow".into()]] {
        let mut stream = StreamingMasker::new(hidden);
        assert_eq!(stream.push("Summary: "), "Summary: ");
        for _ in 0..100 {
            assert_eq!(stream.push("ordinary prose "), "ordinary prose ");
        }
        assert_eq!(stream.push("gh"), "");
        assert_eq!(
            stream.push("p_12345678901234 done!"),
            "«redacted:ghp_…» done!"
        );
        assert_eq!(stream.finish(), "");
    }
}

#[test]
fn trimming_long_prose_preserves_overlapping_code_labels() {
    for heading in ["Summary: ", "Summary "] {
        let prefix = format!(
            "{heading}{}confirmation code is security code is ",
            "ordinary prose ".repeat(6)
        );
        let suffix = "verification code is 000000!";
        let input = format!("{prefix}{suffix}");
        for hidden in [vec![], vec!["violet meadow".into()]] {
            assert!(stored(&input, &hidden).ends_with("verification code is «redacted-secret»!"));
            compare(&input, &hidden, &[&prefix, suffix]);
        }
    }
}

#[test]
fn trimming_prose_does_not_create_a_yaml_field_at_the_start_of_a_line() {
    for heading in ["Summary: ", "Summary! ", "Summary "] {
        let prefix = format!("{heading}{}", "ordinary prose ".repeat(8));
        for suffix in [
            "비밀번호: !!str verification code is 000000!\n",
            "비밀번호: !!str summer\n",
        ] {
            let input = format!("{prefix}{suffix}");
            for hidden in [vec![], vec!["violet meadow".into()]] {
                compare(&input, &hidden, &[&prefix, suffix]);
            }
        }
    }
}

#[test]
fn a_long_masked_value_does_not_delay_decided_text_after_it() {
    let secret = format!("start{}", "violet".repeat(128));
    let mut stream = StreamingMasker::new(vec![secret.clone()]);
    assert_eq!(stream.push(&secret[..600]), "");
    assert_eq!(stream.push(&secret[600..]), "«redacted-secret»");
    assert_eq!(stream.push(" more words "), " more words ");
    assert_eq!(stream.finish(), "");

    let mut stream = StreamingMasker::new(vec![]);
    assert_eq!(stream.push("password=\""), "password=\"");
    for _ in 0..100 {
        assert_eq!(stream.push("sample"), "");
    }
    assert_eq!(stream.push("\" done!"), "«redacted-secret»\" done!");
    assert_eq!(stream.finish(), "");
}

#[test]
fn decided_text_is_visible_before_finish() {
    let mut stream = StreamingMasker::new(vec!["violet meadow".into()]);
    assert_eq!(stream.push("Hello, world! vio"), "Hello, world! ");
    assert_eq!(stream.push("let \n\t"), "");
    assert_eq!(stream.push("meadow is safe!"), "«redacted-secret» is safe!");
    assert_eq!(stream.push(" Here: gh"), " Here: ");
    assert_eq!(stream.push("p_1234"), "");
    assert_eq!(stream.push("5678901234 next!"), "«redacted:ghp_…» next!");
    assert_eq!(stream.push(" vio"), " ");
    assert_eq!(stream.push("lin!"), "violin!");
    assert_eq!(stream.finish(), "");
}

#[test]
fn every_split_and_single_char_deltas_match_the_writer() {
    let hidden = [
        "violet meadow",
        "🦀/한",
        "abc",
        "bcd",
        "pa&ss",
        "xy",
        "redacted",
    ]
    .map(str::to_string);
    let cases = [
        "안녕! violet \n\tmeadow, violet me",
        "abcdbcd abcdabc xxyxy!",
        r#"é \uD83E\uDD80\/\ud55c — pa\u0026ss"#,
        r#"vio\u006cet\tmeadow! \uD83e\uDD80/한"#,
        r#"vio\\u006cet meadow a\\u0062c"#,
        "a «redacted-secret» redacted!",
        "ghp_1234567890 hello ghp_123",
        "word sk-x12AbCd34EF56ghI78jkl. ok",
        "a ghp_1234567890_extra unmasked",
        "Authorization: Bearer a1B2c3D4e5F6g7H8i9J0\nok",
        "before Bearer a1B2c3D4e5F6g7H8i9J0 end",
        "X-API-Key: exampletest\nnext",
        "password: hunter2\nok",
        "password: hunter2 in prose",
        r".ABCDEF.1234=password:\u00violet  meadow",
        "name=password: actual-value in prose",
        "password: \"value\"12345xy",
        "password: \"value\"\ttoken: next",
        "PASSWORD=\"two words here\" ok",
        r#"{"password":"hunter2","id":3}"#,
        "password=hunter2&other=4",
        "ftp://abcdefghijk@host/file end",
        "postgres://joe:password123@localhost",
        "비밀번호는 hunter2입니다",
        "인증 코드: 123456입니다",
        "verification code is \"123456\"",
        "Authorization: Basic abcdef12345\nok",
        "authorization: Basic a1B2c3D4e5F6g7H8i9J0=",
        "bearer example1234567890ABCDEF+1234",
        "token: private\npassword: secret",
        "x-api-key: \"abcde1234567\"",
        "password=\"a value\" other",
        "https://abcdefghijk@example.com",
        "token eyJ1234567890.ABCDEF.1234",
        "[2026-12-26] hello!\n\"안녕\"",
    ];
    for input in cases {
        let mut chars = vec![];
        for (at, ch) in input.char_indices() {
            compare(input, &hidden, &[&input[..at], &input[at..]]);
            chars.push(&input[at..at + ch.len_utf8()]);
        }
        compare(input, &hidden, &chars);
    }
}

#[test]
fn strong_secrets_stay_hidden_through_every_model_delta() {
    let pem = [
        "-----BEGIN ",
        "RSA PRIVATE KEY-----\nfixtureBody\n-----END ",
        "RSA PRIVATE KEY-----",
    ]
    .concat();
    for value in [
        pem,
        ["eyJ", "hbGciOiJIUzI1NiJ9.e30.c2ln"].concat(),
        ["ghp_", "abcde12345xyz"].concat(),
        ["AKIA", "ABCDEFGHIJKLMNOP"].concat(),
        ["sk-", "proj-12345abcde"].concat(),
    ] {
        let hidden = Vec::new();
        let expected = stored(&value, &hidden);
        assert_ne!(expected, value);
        assert!(!expected.contains("fixtureBody"));
        for i in 0..=value.len() {
            compare(&value, &hidden, &[&value[..i], &value[i..]]);
        }
        let chars = (0..value.len())
            .map(|i| &value[i..i + 1])
            .collect::<Vec<_>>();
        compare(&value, &hidden, &chars);
    }
}

#[test]
fn default_input_and_model_previews_agree_with_their_own_writer() {
    for text in ["4111111111111111", "The key: version2026"] {
        let expected = psyche_record::mask_input(text, &[]);
        assert_ne!(expected, text);
        for i in 0..=text.len() {
            let mut user = StreamingMasker::new(vec![]);
            let mut model = StreamingMasker::model(vec![]);
            let pieces = [&text[..i], &text[i..]];
            assert_eq!(
                user.push(pieces[0]) + &user.push(pieces[1]) + &user.finish(),
                expected
            );
            assert_eq!(
                model.push(pieces[0]) + &model.push(pieces[1]) + &model.finish(),
                text
            );
        }
    }
}
