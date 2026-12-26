// SPDX-License-Identifier: MIT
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
    let mut stream = StreamingMasker::new(hidden.to_vec());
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
