// SPDX-License-Identifier: AGPL-3.0-only
//! Keep provider formatting, IDs, annotations and reasoning verbatim.
use serde::Deserialize;
use serde_json::value::RawValue;

#[derive(Deserialize)]
struct Item<'a> {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Part<'a> {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(borrow)]
    text: Option<&'a RawValue>,
    #[serde(borrow)]
    refusal: Option<&'a RawValue>,
}

pub(super) fn mask(raw: &mut String, hidden: &[String]) -> Option<()> {
    let item: Item = serde_json::from_str(raw).ok()?;
    if item.kind.as_deref() != Some("message") {
        return Some(());
    }
    let parts: Vec<Part> = serde_json::from_str(item.content?.get()).ok()?;
    let mut out = String::new();
    let mut cursor = 0;
    for part in parts {
        // Borrowed RawValue identifies the exact token even if another
        // field elsewhere in the object contains identical bytes.
        let token = match part.kind.as_deref() {
            Some("output_text") => part.text?,
            Some("refusal") => part.refusal?,
            _ => continue,
        }
        .get();
        let text: String = serde_json::from_str(token).ok()?;
        let masked = super::stored(&text, hidden, None);
        if masked != text {
            let start = token.as_ptr() as usize - raw.as_ptr() as usize;
            out.push_str(&raw[cursor..start]);
            out.push_str(&serde_json::to_string(&masked).ok()?);
            cursor = start + token.len();
        }
    }
    if cursor != 0 {
        out.push_str(&raw[cursor..]);
        *raw = out;
    }
    Some(())
}
