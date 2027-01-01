// SPDX-License-Identifier: AGPL-3.0-only
//! Fit Markdown answers into Telegram messages.
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::fmt::Write as _;

/// The most characters Telegram accepts in one message.
pub const LIMIT: usize = 4096;
/// A code block that continues in the next message repeats at most this much of its first line.
const LANGUAGE: usize = 32;

/// Telegram counts UTF-16 units, never fewer than the characters.
pub fn units(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// The longest start of `text` that fits, ending between characters.
pub fn start_of(text: &str, room: usize) -> &str {
    let mut used = 0;
    let end = text.char_indices().find(|(_, c)| {
        used += c.len_utf16();
        used > room
    });
    end.map_or(text, |(at, _)| &text[..at])
}

/// The longest end of `text` that fits.
pub fn end_of(text: &str, room: usize) -> &str {
    let mut used = 0;
    let start = text.char_indices().rev().find(|(_, c)| {
        used += c.len_utf16();
        used > room
    });
    start.map_or(text, |(at, c)| &text[at + c.len_utf8()..])
}

/// An open code block.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Fence {
    marker: String,
    language: String,
}

impl Fence {
    fn opens(line: &str) -> Option<Self> {
        let line = line.trim();
        let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let rest = line.trim_start_matches(mark);
        let length = line.len() - rest.len();
        // A long marker is a drawing, and `code` on one line is not a block.
        if !(3..=16).contains(&length) || (mark == '`' && rest.contains('`')) {
            return None;
        }
        let language = rest.split_whitespace().next().unwrap_or_default();
        Some(Self {
            marker: line[..length].into(),
            language: start_of(language, LANGUAGE).into(),
        })
    }

    fn closed_by(&self, line: &str) -> bool {
        let line = line.trim();
        line.len() >= self.marker.len() && line.chars().all(|c| self.marker.starts_with(c))
    }

    /// The code block still open after `text`.
    fn after(mut open: Option<Self>, text: &str) -> Option<Self> {
        for line in text.lines() {
            open = match open {
                Some(fence) if fence.closed_by(line) => None,
                None => Self::opens(line),
                still => still,
            };
        }
        open
    }
}

/// Where to end a message within `window`: between paragraphs, before a code
/// block, at a line, at a space, or in the middle of a long word.
fn cut(window: &str, open: Option<&Fence>) -> usize {
    let (mut paragraph, mut line_end, mut at) = (0, 0, 0);
    let mut fence = open.cloned();
    for line in window.split_inclusive('\n') {
        let was_open = fence.is_some();
        fence = Fence::after(fence, line);
        if !was_open && (fence.is_some() || line.trim().is_empty()) {
            paragraph = at;
        }
        at += line.len();
        if line.ends_with('\n') {
            line_end = at;
        }
    }
    // An early break would leave a message almost empty.
    [paragraph, line_end]
        .into_iter()
        .find(|end| *end > window.len() / 3)
        .or_else(|| window.rfind(' ').filter(|end| *end > window.len() / 3))
        .unwrap_or(window.len())
}

/// Split at most `limit` units into each part. A code block cut in two is
/// closed and opened again, so every part is complete Markdown.
pub fn chunks(text: &str, limit: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut rest = text.trim_end();
    let mut open: Option<Fence> = None;
    while !rest.trim().is_empty() {
        let head = open.as_ref().map_or_else(String::new, |fence| {
            format!("{}{}\n", fence.marker, fence.language)
        });
        if units(&head) + units(rest) <= limit {
            parts.push(head + rest);
            break;
        }
        // Keep room for the newline and the marker that close a block.
        let window = start_of(rest, limit - units(&head) - 17);
        let end = cut(window, open.as_ref());
        let (piece, later) = rest.split_at(end);
        open = Fence::after(open, piece);
        let mut part = head + piece.trim_end();
        if let Some(fence) = &open {
            let _ = write!(part, "\n{}", fence.marker);
        }
        if !piece.trim().is_empty() {
            parts.push(part);
        }
        // Code keeps its indentation.
        rest = if open.is_some() {
            later
        } else {
            later.trim_start_matches(['\n', ' '])
        };
        // Nothing of the block is left, so do not open it again.
        let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
        if open.as_ref().is_some_and(|fence| fence.closed_by(line)) {
            open = None;
            rest = after.trim_start_matches('\n');
        }
    }
    parts
}

/// A code block around text that may hold backticks itself.
pub fn fenced(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let marker = "`".repeat((longest + 1).clamp(3, 16));
    format!("{marker}\n{text}\n{marker}")
}

fn escape(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

/// End with at least `count` line breaks, unless nothing was written yet.
fn breaks(out: &mut String, count: usize) {
    let have = out.len() - out.trim_end_matches('\n').len();
    if !out.is_empty() && have < count {
        out.push_str(&"\n".repeat(count - have));
    }
}

fn trim_breaks(out: &mut String) {
    out.truncate(out.trim_end_matches('\n').len());
}

/// The HTML subset that Telegram reads. It has no headings, lists or tables.
pub fn html(markdown: &str) -> String {
    let options =
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    let mut out = String::new();
    let mut lists: Vec<Option<u64>> = Vec::new();
    let mut links = Vec::new();
    let mut quotes = 0;
    for event in Parser::new_ext(markdown, options) {
        match event {
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                escape(&text, &mut out);
            }
            Event::Code(text) => {
                out.push_str("<code>");
                escape(&text, &mut out);
                out.push_str("</code>");
            }
            Event::SoftBreak | Event::HardBreak => out.push('\n'),
            Event::Rule => {
                breaks(&mut out, 2);
                out.push_str("———\n\n");
            }
            Event::TaskListMarker(done) => out.push_str(if done { "[x] " } else { "[ ] " }),
            Event::Start(tag) => match tag {
                Tag::Heading { .. } => {
                    breaks(&mut out, 2);
                    out.push_str("<b>");
                }
                Tag::Strong => out.push_str("<b>"),
                Tag::Emphasis => out.push_str("<i>"),
                Tag::Strikethrough => out.push_str("<s>"),
                Tag::BlockQuote(_) => {
                    // Telegram refuses a quote within a quote.
                    if quotes == 0 {
                        breaks(&mut out, 2);
                        out.push_str("<blockquote>");
                    }
                    quotes += 1;
                }
                Tag::CodeBlock(kind) => {
                    breaks(&mut out, 1);
                    let language = match kind {
                        CodeBlockKind::Fenced(info) => info
                            .split_whitespace()
                            .next()
                            .unwrap_or_default()
                            .to_owned(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    out.push_str("<pre><code class=\"language-");
                    escape(
                        if language.is_empty() {
                            "text"
                        } else {
                            &language
                        },
                        &mut out,
                    );
                    out.push_str("\">");
                }
                Tag::List(first) => {
                    breaks(&mut out, if lists.is_empty() { 2 } else { 1 });
                    lists.push(first);
                }
                Tag::Item => {
                    breaks(&mut out, 1);
                    out.push_str(&"  ".repeat(lists.len().saturating_sub(1)));
                    match lists.last_mut() {
                        Some(Some(number)) => {
                            let _ = write!(out, "{number}. ");
                            *number += 1;
                        }
                        _ => out.push_str("• "),
                    }
                }
                Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                    let web = ["https://", "http://", "mailto:", "tg://"]
                        .iter()
                        .any(|scheme| dest_url.starts_with(scheme));
                    if web {
                        out.push_str("<a href=\"");
                        escape(&dest_url, &mut out);
                        out.push_str("\">");
                    }
                    links.push(web);
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph | TagEnd::Table => breaks(&mut out, 2),
                TagEnd::Heading(_) => out.push_str("</b>\n\n"),
                TagEnd::Strong => out.push_str("</b>"),
                TagEnd::Emphasis => out.push_str("</i>"),
                TagEnd::Strikethrough => out.push_str("</s>"),
                TagEnd::BlockQuote(_) => {
                    quotes -= 1;
                    if quotes == 0 {
                        trim_breaks(&mut out);
                        out.push_str("</blockquote>\n\n");
                    }
                }
                TagEnd::CodeBlock => {
                    trim_breaks(&mut out);
                    out.push_str("</code></pre>\n\n");
                }
                TagEnd::List(_) => {
                    lists.pop();
                    breaks(&mut out, if lists.is_empty() { 2 } else { 1 });
                }
                TagEnd::Item | TagEnd::HtmlBlock => breaks(&mut out, 1),
                TagEnd::TableCell => out.push_str(" | "),
                TagEnd::TableHead | TagEnd::TableRow => {
                    out.truncate(out.trim_end_matches(" | ").len());
                    out.push('\n');
                }
                TagEnd::Link | TagEnd::Image if links.pop() == Some(true) => {
                    out.push_str("</a>");
                }
                _ => {}
            },
            _ => {}
        }
    }
    trim_breaks(&mut out);
    out
}

/// The words of an answer as someone would read them out, and whether nothing
/// that matters is missing. Code, tables and addresses are for the eyes.
pub fn spoken(markdown: &str) -> (String, bool) {
    let options =
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    let (mut out, mut whole) = (String::new(), true);
    let mut lists: Vec<Option<u64>> = Vec::new();
    // Inside a code block or a table.
    let mut silent = false;
    for event in Parser::new_ext(markdown, options) {
        match event {
            Event::Start(Tag::CodeBlock(_) | Tag::Table(_)) => (silent, whole) = (true, false),
            Event::End(TagEnd::CodeBlock | TagEnd::Table) => silent = false,
            _ if silent => {}
            Event::Text(text) | Event::Code(text) => {
                for word in text.split_inclusive(char::is_whitespace) {
                    match ["https://", "http://"].iter().find_map(|at| word.find(at)) {
                        Some(at) => {
                            out.push_str(&word[..at]);
                            whole = false;
                        }
                        None => out.push_str(word),
                    }
                }
            }
            Event::SoftBreak | Event::HardBreak => out.push('\n'),
            Event::Start(Tag::Link { .. } | Tag::Image { .. })
            | Event::TaskListMarker(_)
            | Event::Html(_)
            | Event::InlineHtml(_) => whole = false,
            Event::Start(Tag::List(first)) => {
                breaks(&mut out, 1);
                lists.push(first);
            }
            Event::End(TagEnd::List(_)) => drop(lists.pop()),
            Event::Start(Tag::Item) => {
                breaks(&mut out, 1);
                if let Some(Some(number)) = lists.last_mut() {
                    let _ = write!(out, "{number}. ");
                    *number += 1;
                }
            }
            Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item) => {
                breaks(&mut out, 1);
            }
            _ => {}
        }
    }
    (out.trim().to_owned(), whole)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything but white space and the repeated block markers survives.
    fn letters(text: &str) -> String {
        text.chars()
            .filter(|c| !c.is_whitespace() && *c != '`')
            .collect()
    }

    #[test]
    fn long_korean_text_splits_between_characters_and_loses_nothing() {
        let paragraph = "오늘은 자두 세 병을 옮겼습니다. 😀 내일은 창고를 정리합니다.\n";
        for text in [
            paragraph.repeat(400),
            format!("{paragraph}\n").repeat(400),
            "가".repeat(10_000),
            "😀".repeat(5_000),
        ] {
            let parts = chunks(&text, LIMIT);
            assert!(parts.len() > 1);
            assert!(parts.iter().all(|part| units(part) <= LIMIT));
            assert_eq!(letters(&parts.concat()), letters(&text));
        }
        assert_eq!(chunks("짧은 답", LIMIT), ["짧은 답"]);
        assert!(chunks(" \n", LIMIT).is_empty());
    }

    #[test]
    fn paragraphs_stay_whole_when_they_fit() {
        let text = format!("{}\n\n{}", "a ".repeat(1500), "b ".repeat(1500));
        let parts = chunks(&text, LIMIT);
        assert_eq!(parts.len(), 2);
        assert!(!parts[0].contains('b') && !parts[1].contains('a'));
    }

    #[test]
    fn a_split_code_block_is_closed_and_opened_again() {
        let code = "    let 자두 = plums(3);\n".repeat(600);
        let text = format!("Before\n\n```rust\n{code}```\n\nAfter");
        let parts = chunks(&text, LIMIT);
        assert!(parts.len() > 2);
        for part in &parts {
            assert!(units(part) <= LIMIT);
            assert_eq!(Fence::after(None, part), None, "{part}");
        }
        for part in &parts[1..parts.len() - 1] {
            // The first line of code keeps its indentation.
            assert!(part.starts_with("```rust\n    let"), "{}", &part[..40]);
        }
        assert!(parts.last().unwrap().ends_with("After"));
        let count: usize = parts.iter().map(|p| p.matches("plums(3)").count()).sum();
        assert_eq!(count, 600);
    }

    #[test]
    fn a_block_that_fits_moves_to_the_next_message_whole() {
        let text = format!("{}\n```\n{}```", "word ".repeat(600), "code\n".repeat(400));
        let parts = chunks(&text, LIMIT);
        assert_eq!(parts.len(), 2);
        assert!(!parts[0].contains("```"));
        assert!(parts[1].starts_with("```\ncode"));
    }

    #[test]
    fn any_size_and_shape_ends_and_fits() {
        let text = "`````md\n```\n한글 text\n```\n`````\n\nplain ``` words\n".repeat(30);
        for limit in 70..300 {
            for part in chunks(&text, limit) {
                assert!(units(&part) <= limit, "{limit}: {part}");
            }
        }
    }

    #[test]
    fn markdown_becomes_the_html_telegram_reads() {
        let text = "# Plan\n\nUse **a < b** and `x & y`.\n\n- one\n- two\n  1. deep\n\n> quoted\n\n```rust\nlet a = 1;\n```\n\n[file](/tmp/x)";
        let shown = html(text);
        assert_eq!(
            shown,
            "<b>Plan</b>\n\nUse <b>a &lt; b</b> and <code>x &amp; y</code>.\n\n• one\n• two\n  1. deep\n\n<blockquote>quoted</blockquote>\n\n<pre><code class=\"language-rust\">let a = 1;</code></pre>\n\nfile"
        );
        assert_eq!(
            html("[site](https://a.example/?q=1&r=2)"),
            "<a href=\"https://a.example/?q=1&amp;r=2\">site</a>"
        );
        assert_eq!(html("|a|b|\n|-|-|\n|1|2|"), "a | b\n1 | 2");
        assert_eq!(html("<script>"), "&lt;script&gt;");
    }

    #[test]
    fn speech_leaves_out_what_is_for_the_eyes_and_says_so() {
        let plain = "# 자두\n\n**세 병** 남았습니다. `plums` 파일을 보세요.\n\n1. 하나\n2. 둘";
        let words = "자두\n세 병 남았습니다. plums 파일을 보세요.\n1. 하나\n2. 둘";
        assert_eq!(spoken(plain), (words.into(), true));
        for (markdown, words) in [
            ("Run this:\n\n```sh\nls\n```\n\nDone.", "Run this:\nDone."),
            ("|a|b|\n|-|-|\n|1|2|", ""),
            ("See [the plan](https://a.example).", "See the plan."),
            ("See https://a.example/?q=1 now", "See now"),
        ] {
            assert_eq!(spoken(markdown), (words.into(), false), "{markdown}");
        }
    }

    #[test]
    fn quoted_backticks_cannot_end_the_block_around_them() {
        let shown = html(&fenced("a\n```\n**b**"));
        assert!(shown.contains("```\n**b**"), "{shown}");
        assert!(!shown.contains("<b>"));
    }
}
