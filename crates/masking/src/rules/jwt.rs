// SPDX-License-Identifier: AGPL-3.0-only
//! Recognize compact JWTs by syntax alone. This is not signature verification.
use std::{borrow::Cow, sync::LazyLock};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as URL};
use regex::Regex;
use serde_json::Value;

use super::SECRET;

fn object(part: &str) -> Option<Value> {
    let bytes = URL.decode(part).ok()?;
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
}

pub(super) fn mask(text: &str) -> Cow<'_, str> {
    // A JSON object beginning with '{' followed by a quote, whitespace or '}'.
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(e[wy3][A-Za-z0-9_-]+)\.([A-Za-z0-9_-]+)\.([A-Za-z0-9_-]*)").unwrap()
    });
    if !text.contains('.') {
        return Cow::Borrowed(text);
    }
    let mut out = String::new();
    let mut copied = 0;
    let mut search = 0;
    while let Some(parts) = TOKEN.captures_at(text, search) {
        let span = parts.get(0).unwrap();
        // A rejected prefix such as "ewallet." can consume the real header
        // as its payload. Retry at the next segment, never at every byte.
        search = parts.get(2).unwrap().start();
        let tail = &text[span.end()..];
        // Leave sentence punctuation outside the token. A fourth segment
        // or padding is not part of the compact serialization.
        if tail.starts_with('=')
            || tail
                .strip_prefix('.')
                .is_some_and(|s| s.starts_with(super::token_char))
        {
            continue;
        }
        // A hyphen joins prose and also belongs to the base64url alphabet.
        // Try the complete header first, then a joined token after a label
        // such as "new-". Never decode every suffix of a long candidate.
        let part = &parts[1];
        let (offset, header) = if let Some(header) = object(part) {
            (0, header)
        } else if let Some(join) = part.rfind("-e")
            && let Some(header) = object(&part[join + 1..])
        {
            (join + 1, header)
        } else {
            continue;
        };
        if object(&parts[2]).is_none()
            || (parts[3].is_empty() && header["alg"] != "none")
            || URL.decode(&parts[3]).is_err()
        {
            continue;
        }
        out.push_str(&text[copied..span.start() + offset]);
        out.push_str(SECRET);
        copied = span.end();
        search = copied;
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}
