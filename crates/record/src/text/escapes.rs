// SPDX-License-Identifier: MIT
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
    let first = u16::from_str_radix(text.get(2..6)?, 16).ok()?;
    if (0xd800..=0xdbff).contains(&first) {
        let second = u16::from_str_radix(text.get(6..12)?.strip_prefix("\\u")?, 16).ok()?;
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
    let mut layers = Vec::new();
    let mut current = text;
    let mut boundary = cut;
    loop {
        for (at, ch) in current.char_indices() {
            let end = super::match_end(current, hidden, boundary, at, ch);
            if end > at {
                let mut span = at..end;
                for layer in layers.iter().rev() {
                    let layer: &Decoded = layer;
                    span = layer.original(span.start)..layer.original(span.end);
                }
                spans.push(span);
            }
        }
        if !current.contains('\\') {
            break;
        }
        let decoded = Decoded::new(current);
        if decoded.offsets.is_empty() {
            break;
        }
        if layers.len() == 8 {
            return psyche_masking::SECRET.into();
        }
        boundary = boundary.map(|pos| decoded.text.len() - (current.len() - pos));
        layers.push(decoded);
        current = &layers[layers.len() - 1].text;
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
