// SPDX-License-Identifier: AGPL-3.0-only
//! Ordinary code and everyday text pass byte for byte.
use psys_masking::*;

#[test]
fn every_text_passes_through_byte_for_byte() {
    for text in [
        "",
        "use std::pin::Pin;\nlet pin: Pin<Box<F>> = Box::pin(future);",
        "max_token: 4096",
        "pin: 13",
        "password: z.string().min(8)",
        "\"비밀번호는 8자 이상\"",
        ".sk-fading-circle { width: 40px }",
        "postgres://postgres:postgres@localhost:5432/app",
        "const pageToken = response.nextPageToken",
        "'input-otp': '^1.2.4'",
        "토큰: 4096, 인증 코드: 123456",
        "card 4111111111111111 and password=spring882",
        "https://example.org/?token=abcdef123456\0\r\n",
    ] {
        assert_eq!(model_content(text), text);
        assert_eq!(file_content(text, false), text);
        assert_eq!(file_content(text, true), text);
        assert_eq!(undecided_start(text), text.len());
        assert_eq!(discardable_prefix(text), text.len());
        assert!(!continues_line(text));
        assert_eq!(marker_len(text), 0);
    }
}

#[test]
fn only_a_leading_fixed_marker_has_a_length() {
    for marker in [SECRET, KEY_MASK] {
        assert_eq!(marker_len(&format!("{marker} after")), marker.len());
        assert_eq!(marker_len(&format!("before {marker}")), 0);
    }
}
