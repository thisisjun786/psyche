// SPDX-License-Identifier: AGPL-3.0-only
//! Property-based tests and real `/bin/sh` differential oracle for the shared
//! shell command splitter (`psys_tools::shell`).
use proptest::{collection::vec, prelude::*};
use psys_tools::shell;
use std::process::Command;

/// A generated shell word together with its shell-syntax spelling.
#[derive(Clone, Debug)]
struct Piece {
    syntax: String,
    expected: String,
}

fn plain_word() -> impl Strategy<Value = Piece> {
    prop::sample::select(vec![
        "alpha",
        "cargo",
        "src/lib.rs",
        "--flag=value",
        "한글",
        "경로/파일.rs",
        "테스트_123",
        "a-b.c",
        "42",
    ])
    .prop_map(|s| Piece {
        syntax: s.to_owned(),
        expected: s.to_owned(),
    })
}

fn single_quoted_piece() -> impl Strategy<Value = Piece> {
    prop::sample::select(vec![
        "",
        "hello world",
        "a | b ; c && d",
        "한글 공백 경로",
        "keep\\backslash\\n",
        "$HOME $(noop) `noop` #not-comment",
        "\"double\" inside",
        "  leading and trailing  ",
    ])
    .prop_map(|s| Piece {
        syntax: format!("'{s}'"),
        expected: s.to_owned(),
    })
}

fn double_quoted_piece() -> impl Strategy<Value = Piece> {
    prop::sample::select(vec![
        ("", ""),
        ("hello world", "hello world"),
        ("한글 경로/파일", "한글 경로/파일"),
        ("a | b ; c", "a | b ; c"),
        ("quote \\\" here", "quote \" here"),
        ("slash \\\\ here", "slash \\ here"),
        ("keep \\n literal", "keep \\n literal"),
        ("keep \\/ literal", "keep \\/ literal"),
        ("line\\\njoined", "linejoined"),
        ("escaped \\$var", "escaped $var"),
        ("escaped \\`tick\\`", "escaped `tick`"),
    ])
    .prop_map(|(raw, expected)| Piece {
        syntax: format!("\"{raw}\""),
        expected: expected.to_owned(),
    })
}

fn backslash_piece() -> impl Strategy<Value = Piece> {
    prop::sample::select(vec![
        ("a\\ b", "a b"),
        ("foo\\|bar", "foo|bar"),
        ("semi\\;colon", "semi;colon"),
        ("한글\\ 경로", "한글 경로"),
        ("line\\\ncont", "linecont"),
        ("hash\\#tag", "hash#tag"),
    ])
    .prop_map(|(syntax, expected)| Piece {
        syntax: syntax.to_owned(),
        expected: expected.to_owned(),
    })
}

fn shell_word() -> impl Strategy<Value = Piece> {
    // Allow 1..=3 adjacent pieces concatenated into one shell word (e.g. 'a'"b"c\ d).
    vec(
        prop_oneof![
            plain_word(),
            single_quoted_piece(),
            double_quoted_piece(),
            backslash_piece(),
        ],
        1..=3,
    )
    .prop_map(|parts| Piece {
        syntax: parts.iter().map(|p| p.syntax.as_str()).collect(),
        expected: parts.iter().map(|p| p.expected.as_str()).collect(),
    })
}

/// Ask real `/bin/sh` to parse `args_syntax` and return the exact NUL-separated argv.
fn real_sh_argv(args_syntax: &str) -> Vec<String> {
    let script = format!(
        "probe() {{ for a in \"$@\"; do printf '%s\\0' \"$a\"; done; }}\nprobe {args_syntax}"
    );
    let out = Command::new("/bin/sh")
        .args(["-c", &script])
        .output()
        .expect("run /bin/sh");
    assert!(
        out.status.success(),
        "sh failed on {script:?}: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut bytes = out.stdout.as_slice();
    let mut words = Vec::new();
    while let Some(pos) = bytes.iter().position(|&b| b == 0) {
        words.push(String::from_utf8(bytes[..pos].to_vec()).expect("utf8"));
        bytes = &bytes[pos + 1..];
    }
    assert!(bytes.is_empty(), "trailing non-NUL bytes: {bytes:?}");
    words
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Invariant: `shell::split` never panics on arbitrary UTF-8 or adversarial punctuation.
    #[test]
    fn prop_split_never_panics_on_arbitrary_input(
        input in prop_oneof![
            ".*",
            "[ '\"\\\\|&;<>()$#`\\n\\t한글a-z0-9/=-]{0,80}",
        ]
    ) {
        let _ = shell::split(&input, false);
        let _ = shell::split(&input, true);
    }

    /// Invariant: unclosed quotes, trailing escapes, and unquoted heredocs always return `None`.
    #[test]
    fn prop_split_rejects_incomplete_or_heredoc_forms(
        prefix in "[a-z0-9 _/-]{0,20}",
        kind in 0_u8..4,
    ) {
        let cmd = match kind {
            0 => format!("{prefix} 'unclosed"),
            1 => format!("{prefix} \"unclosed"),
            2 => format!("{prefix} trailing\\"),
            _ => format!("{prefix} cat <<EOF\nhello\nEOF"),
        };
        prop_assert_eq!(shell::split(&cmd, false), None, "{:?}", cmd);
        prop_assert_eq!(shell::split(&cmd, true), None, "{:?}", cmd);
    }

    /// Invariant: commands without substitutions or parentheses parse identically in both modes.
    #[test]
    fn prop_split_modes_agree_without_substitutions_or_parens(
        stages in vec(vec(plain_word(), 1..=4), 1..=3),
        sep in prop::sample::select(vec![" | ", " ; ", " && ", " || ", "\n"]),
    ) {
        let cmd: String = stages
            .iter()
            .map(|words| {
                words
                    .iter()
                    .map(|w| w.syntax.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect::<Vec<_>>()
            .join(sep);
        let a = shell::split(&cmd, false);
        let b = shell::split(&cmd, true);
        prop_assert_eq!(a.as_ref().map(|(p, _)| p), b.as_ref().map(|(p, _)| p), "{}", cmd);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// Pillar 4 real `/bin/sh` differential oracle: for generated multi-word commands
    /// with single/double quotes, backslash escapes, UTF-8/Korean paths, spaces, empty
    /// quoted args, and comments, `shell::split` extracts the exact argv that real
    /// `/bin/sh` passes to the program.
    #[test]
    fn prop_split_matches_real_sh_word_splitting(
        words in vec(shell_word(), 1..=6),
        spaces in vec(prop::sample::select(vec![" ", "  ", "\t"]), 1..=6),
        trailing_comment in prop::option::of(prop::sample::select(vec![
            " # comment | with ; ops",
            " # 한글 주석",
        ])),
    ) {
        let mut args_syntax = String::new();
        for (i, w) in words.iter().enumerate() {
            if i > 0 {
                args_syntax.push_str(spaces[i % spaces.len()]);
            }
            args_syntax.push_str(&w.syntax);
        }
        if let Some(comment) = trailing_comment {
            args_syntax.push_str(comment);
        }
        let sh_words = real_sh_argv(&args_syntax);
        let expected: Vec<String> = words.iter().map(|w| w.expected.clone()).collect();
        prop_assert_eq!(&sh_words, &expected, "generator mismatch vs /bin/sh: {}", args_syntax);

        let cmd = format!("probe {args_syntax}");
        for substitutions in [false, true] {
            let (pipelines, either) = shell::split(&cmd, substitutions)
                .unwrap_or_else(|| panic!("split({substitutions}) returned None for {cmd:?}"));
            prop_assert!(!either, "{cmd:?}");
            prop_assert_eq!(pipelines.len(), 1, "{:?}", cmd);
            prop_assert_eq!(pipelines[0].len(), 1, "{:?}", cmd);
            prop_assert_eq!(&pipelines[0][0][0], "probe");
            prop_assert_eq!(
                &pipelines[0][0][1..],
                sh_words.as_slice(),
                "split({}) != /bin/sh on {:?}",
                substitutions,
                cmd
            );
        }
    }
}
