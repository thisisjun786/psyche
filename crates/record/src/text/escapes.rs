// SPDX-License-Identifier: AGPL-3.0-only
//! Match decoded output but replace only the original bytes of each match.
use std::ops::Range;

fn escape(text: &str) -> Option<(char, usize)> {
    let code = *text.as_bytes().get(1)?;
    if code != b'u' {
        let ch = match code {
            b'"' | b'/' | b'\\' => char::from(code),
            b'b' => '\x08',
            b'f' => '\x0c',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            _ => return None,
        };
        return Some((ch, 2));
    }
    // Integer parsing accepts a leading plus. A JSON code unit never does.
    let unit = |digits: &str| {
        if !digits.as_bytes().iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        u16::from_str_radix(digits, 16).ok()
    };
    let first = unit(text.get(2..6)?)?;
    if (0xd800..=0xdbff).contains(&first) {
        let second = unit(text.get(6..12)?.strip_prefix("\\u")?)?;
        let ch = char::decode_utf16([first, second]).next()?.ok()?;
        Some((ch, 12))
    } else {
        Some((char::from_u32(first.into())?, 6))
    }
}

// Track only changed boundaries. Most output bytes need no offset table.
struct Decoded {
    text: String,
    offsets: Vec<(usize, usize)>,
}

impl Decoded {
    fn new(text: &str) -> Self {
        let mut decoded = String::with_capacity(text.len());
        let mut offsets = Vec::new();
        let mut at = 0;
        while let Some(i) = text[at..].find('\\') {
            decoded.push_str(&text[at..at + i]);
            at += i;
            if let Some((ch, len)) = escape(&text[at..]) {
                decoded.push(ch);
                at += len;
                offsets.push((decoded.len(), at - decoded.len()));
            } else {
                decoded.push('\\');
                at += 1;
            }
        }
        decoded.push_str(&text[at..]);
        Self {
            text: decoded,
            offsets,
        }
    }

    fn original(&self, pos: usize) -> usize {
        let n = self.offsets.partition_point(|&(end, _)| end <= pos);
        pos + self.offsets[..n].last().map_or(0, |&(_, delta)| delta)
    }
}

pub(super) fn mask(text: &str, hidden: &[String], cut: Option<usize>) -> String {
    let mut spans: Vec<Range<usize>> = Vec::new();
    // Decode the captured prefix separately if the suffix itself contains
    // escapes. Decoding across the cut could otherwise move it inside UTF-8.
    if let Some(end) = cut
        && end < text.len()
    {
        collect(&text[..end], hidden, Some(end), &mut spans);
        collect(text, hidden, None, &mut spans);
    } else {
        collect(text, hidden, cut, &mut spans);
    }
    spans.sort_unstable_by_key(|span| span.start);
    let mut out = String::with_capacity(text.len());
    let mut end = 0;
    for span in spans {
        if end == 0 || span.start > end {
            out.push_str(&text[end..span.start]);
            out.push_str(psyche_masking::SECRET);
        }
        end = end.max(span.end);
    }
    out.push_str(&text[end..]);
    out
}

fn collect(
    text: &str,
    hidden: &[String],
    mut boundary: Option<usize>,
    spans: &mut Vec<Range<usize>>,
) {
    let mut layers: Vec<Decoded> = Vec::new();
    let mut current = text;
    loop {
        for (at, _, end) in super::matches_in(current, hidden, boundary) {
            if end > at {
                let mut span = at..end;
                for layer in layers.iter().rev() {
                    span = layer.original(span.start)..layer.original(span.end);
                }
                spans.push(span);
            }
        }
        if layers.len() == 8 || !current.contains('\\') {
            break;
        }
        let decoded = Decoded::new(current);
        if decoded.offsets.is_empty() {
            break;
        }
        boundary = boundary.map(|pos| decoded.text.len() - (current.len() - pos));
        layers.push(decoded);
        current = &layers[layers.len() - 1].text;
    }
}

// A piece can stop after a backslash, partway through a hex unit, or
// between surrogate halves. A prefix just before it is still undecided.
fn unfinished(text: &str) -> usize {
    let start = text.ceil_char_boundary(text.len().saturating_sub(11));
    for (offset, _) in text[start..].char_indices() {
        let i = start + offset;
        let suffix = &text[i..];
        if suffix == "\\" {
            return i;
        }
        if let Some(hex) = suffix.strip_prefix("\\u") {
            if hex.len() < 4 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return i;
            }
            if let Some(unit) = hex.get(..4)
                && u16::from_str_radix(unit, 16).is_ok_and(|u| (0xd800..=0xdbff).contains(&u))
                && hex.len() < 10
            {
                return i;
            }
        }
    }
    text.len()
}

pub(super) fn pending(text: &str, hidden: &[String], layers: usize) -> usize {
    if hidden.is_empty() {
        return text.len();
    }
    let mut end = unfinished(text);
    if let Some(i) = text.rfind(['«', '[']) {
        let tail = &text[i..];
        if psyche_masking::SECRET.starts_with(tail) && tail != psyche_masking::SECRET
            || psyche_masking::KEY_MASK.starts_with(tail) && tail != psyche_masking::KEY_MASK
            || tail.starts_with("«redacted:") && !tail.contains('»')
        {
            end = end.min(i);
        }
    }
    if layers != 0 && text.contains('\\') {
        let decoded = Decoded::new(text);
        if !decoded.offsets.is_empty() {
            end = end.min(decoded.original(pending(&decoded.text, hidden, layers - 1)));
        }
    }
    let prefix = &text[..end];
    for (i, ch) in prefix.char_indices() {
        let rest = &prefix[i..];
        if hidden.iter().any(|value| {
            (value.starts_with(ch) || value.trim_start().starts_with(ch))
                && super::matched(rest, value, true) == Some(rest.len())
                && super::matched(rest, value, false) != Some(rest.len())
        }) {
            return i;
        }
    }
    end
}
