//! Views of the complete text held by the record. Mask the whole result
//! before taking a view so a boundary cannot split a secret.

const PAGE: usize = 48 * 1024;

/// Hard limit for retained tool data, before masking and paging.
pub const MAX_BYTES: usize = 8 * 1024 * 1024;

/// Return one UTF-8 page and the byte offset of the next, if any.
pub fn page(text: &str, offset: usize) -> Option<(&str, Option<usize>)> {
    let rest = text.get(offset..)?;
    let length = rest.floor_char_boundary(PAGE);
    let next = (length < rest.len()).then_some(offset + length);
    Some((&rest[..length], next))
}

/// Keep diagnostics at the end of shell output and the start of file data.
pub fn preview(name: &str, text: &str) -> String {
    if text.len() <= PAGE {
        return text.to_owned();
    }
    if name == "shell" {
        let start = text.ceil_char_boundary(text.len() - PAGE);
        format!(
            "[Showing tail from byte {start}. Full output starts at byte 0.]\n{}",
            &text[start..]
        )
    } else {
        let end = text.floor_char_boundary(PAGE);
        format!("{}\n[Full output continues at byte {end}.]", &text[..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_lines_are_recoverable_even_at_split_codepoints() {
        let text = format!("{}{}end", "a".repeat(PAGE - 1), "🍊".repeat(PAGE));
        let mut cursor = Some(0);
        let mut complete = String::new();
        while let Some(offset) = cursor {
            let (part, next) = page(&text, offset).unwrap();
            assert!(!part.is_empty() && part.len() <= PAGE);
            complete.push_str(part);
            cursor = next;
        }
        assert_eq!(complete, text);
        assert!(page(&text, PAGE).is_none());
        assert!(preview("shell", &text).ends_with("🍊end"));
        assert!(preview("read", &text).ends_with(&format!("byte {}.]", PAGE - 1)));
        assert_eq!(preview("read", "small"), "small");
    }
}
