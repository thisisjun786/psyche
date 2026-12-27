// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

//! Read-only answer layout adapted from Localix CLI's Markdown and table renderers.

use crate::editor::{printable, width, wrap};
use flowdown::{Align, Dialect, Kind, Node, Task};
use flowdown_widgets::{Catalog, Section, Sections};

pub(crate) fn render(text: &str, columns: usize) -> Vec<String> {
    let columns = columns.max(1);
    // Only flatten color spans. Keep logic and reply forms (including tab labels)
    // in ordinary Markdown, without expanding branches or interpreting widgets.
    let doc = if text.contains("{#") || text.contains("[!") {
        flowdown::parse_as(text, Dialect::Github)
    } else {
        let colors = Catalog::new(Sections::of(&[Section::Colors]));
        flowdown::parse_widgets(text, &colors.widgets())
    };
    if doc.root().first().is_none() || too_deep(doc.root(), 48) || surplus_cells(text) {
        return wrap(&printable(text), columns);
    }
    block(doc.root(), columns)
}

// Markdown discards cells past the header. Show the source if that could lose text.
fn surplus_cells(text: &str) -> bool {
    let mut limit = usize::MAX;
    for line in text.lines() {
        let line = line.trim().trim_start_matches(['>', ' ', '\t']);
        if line.is_empty() {
            limit = usize::MAX;
        } else if line.contains('|') {
            let row = line.replace("\\|", "_");
            let cells = row.split('|').count()
                - usize::from(row.starts_with('|'))
                - usize::from(row.ends_with('|'));
            if cells > limit {
                return true;
            }
            if row.contains('-') && row.trim_matches([':', '-', '|', ' ', '\t']).is_empty() {
                limit = cells;
            }
        }
    }
    false
}

fn too_deep(node: Node<'_>, remaining: usize) -> bool {
    remaining == 0 || node.children().any(|child| too_deep(child, remaining - 1))
}

fn block(node: Node<'_>, columns: usize) -> Vec<String> {
    match node.kind() {
        Kind::Paragraph | Kind::Heading(_) => wrap(&inline(node), columns),
        Kind::Rule => vec!["-".repeat(columns.min(40))],
        Kind::Table => table(node, columns),
        Kind::CodeBlock => {
            let code = format!("```{}\n{}```", node.info(), node.text());
            wrap(&printable(&code), columns)
        }
        Kind::HtmlBlock | Kind::MathBlock => {
            let text = node.text().strip_suffix('\n').unwrap_or(node.text());
            wrap(&printable(text), columns)
        }
        _ => blocks(node, columns),
    }
}

fn blocks(parent: Node<'_>, columns: usize) -> Vec<String> {
    let mut out = Vec::new();
    let kind = parent.kind();
    let quote = kind == Kind::Quote;
    let tight = matches!(kind, Kind::List { tight: true, .. } | Kind::Item(_));
    for (index, child) in parent.children().enumerate() {
        if index > 0 && !tight {
            out.push(if quote { ">".into() } else { String::new() });
        }
        let mut marker = match kind {
            Kind::Quote => "> ".into(),
            Kind::Footnotes => format!("[{}] ", child.start()),
            Kind::List { ordered: true, .. } => format!("{}. ", parent.start() as usize + index),
            _ => String::new(),
        };
        match child.kind() {
            Kind::Item(Task::Done) => marker.push_str("[x] "),
            Kind::Item(Task::Todo) => marker.push_str("[ ] "),
            Kind::Item(_) if marker.is_empty() => marker.push_str("- "),
            _ => {}
        }
        if marker.len() > columns.saturating_sub(2) {
            out.extend(wrap(marker.trim_end(), columns));
            marker.clear();
        }
        let mut rows = block(child, columns - marker.len());
        if rows.is_empty() && !marker.is_empty() {
            out.push(marker.trim_end().into());
        }
        let pad = " ".repeat(marker.len());
        for (i, row) in rows.iter_mut().enumerate() {
            let mut prefix: &str = if quote || i == 0 { &marker } else { &pad };
            if row.is_empty() {
                prefix = prefix.trim_end();
            }
            row.insert_str(0, prefix);
        }
        out.extend(rows);
    }
    out
}

fn inline(node: Node<'_>) -> String {
    fn append(node: Node<'_>, text: &mut String) {
        let start = text.len();
        match node.kind() {
            Kind::SoftBreak => text.push(' '),
            Kind::HardBreak => text.push('\n'),
            Kind::FootnoteRef => text.push_str(&format!("[{}]", node.start())),
            Kind::Strike => text.push_str("~~"),
            _ => text.push_str(node.text()),
        }
        for child in node.children() {
            append(child, text);
        }
        if node.kind() == Kind::Strike {
            text.push_str("~~");
        }
        for extra in [node.dest(), node.title()] {
            let label = &text[start..];
            let bare = label.starts_with("www.") && extra.strip_prefix("http://") == Some(label);
            if !extra.is_empty() && label != extra && !bare {
                text.push_str(&format!(" ({extra})"));
            }
        }
    }
    let mut text = String::new();
    append(node, &mut text);
    // Entities in text and destinations can decode into terminal controls.
    printable(&text)
}

fn table(node: Node<'_>, columns: usize) -> Vec<String> {
    let align = node.aligns();
    let count = align.len();
    let cell = |node: Node<'_>| inline(node).replace('\n', " ");
    let row = |r: Node<'_>| r.children().map(cell).collect::<Vec<_>>();
    let rows: Vec<_> = node.children().map(row).collect();
    let mut out = Vec::new();
    // Two display cells per column leave room for a Hangul syllable.
    if count == 0 || columns < count * 5 + 1 || rows.iter().any(|r| r.len() != count) {
        let rows: Vec<_> = rows.iter().map(|r| r.join("\n")).collect();
        return wrap(&rows.join("\n\n"), columns);
    }

    let sizes = widths(&rows, count, columns - count * 3 - 1);
    let mut rule = String::from("+");
    for size in &sizes {
        rule.push_str(&"-".repeat(size + 2));
        rule.push('+');
    }
    let lay = |row: Vec<String>| row.iter().zip(&sizes).map(|(s, &n)| wrap(s, n)).collect();
    let laid: Vec<Vec<_>> = rows.into_iter().map(lay).collect();
    // Separate body rows when at least half of them run to three lines.
    let last = laid.len().saturating_sub(1);
    let tall = |r: &&Vec<Vec<String>>| r.iter().any(|cell| cell.len() >= 3);
    let ruled = laid.iter().skip(1).filter(tall).count() * 2 >= last;
    for (index, row) in laid.iter().enumerate() {
        for line in 0..row.iter().map(Vec::len).max().unwrap_or(1).max(1) {
            let mut rendered = String::from("|");
            for ((cell, size), align) in row.iter().zip(&sizes).zip(align) {
                let text = cell.get(line).map_or("", String::as_str);
                let pad = size.saturating_sub(width(text));
                let left = match align {
                    Align::Right => pad,
                    Align::Center => pad / 2,
                    _ => 0,
                };
                rendered.push_str(&" ".repeat(left + 1));
                rendered.push_str(text);
                rendered.push_str(&" ".repeat(pad - left + 1));
                rendered.push('|');
            }
            out.push(rendered);
        }
        if index == 0 || (index < last && ruled) {
            out.push(rule.clone());
        }
    }
    out
}

// Start with each column's longest word up to an equal share, then distribute
// spare space in proportion to how much of each widest cell still needs it.
fn widths(rows: &[Vec<String>], count: usize, budget: usize) -> Vec<usize> {
    let mut most = vec![1; count];
    let mut least = vec![1; count];
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            most[i] = most[i].max(width(cell));
            let word = cell.split(' ').map(width).max().unwrap_or(0);
            least[i] = least[i].max(word.min(budget / count));
        }
    }
    let total = most.iter().sum::<usize>();
    if total <= budget {
        return most;
    }
    let used = least.iter().sum::<usize>();
    let (mut spare, mut wanted) = (budget - used, total - used);
    for (size, max) in least.iter_mut().zip(most) {
        let more = max - *size;
        let extra = more * spare / wanted.max(1);
        *size += extra;
        spare -= extra;
        wanted -= more;
    }
    least
}

#[cfg(test)]
mod tests {
    use super::render;
    use crate::editor::width;

    const HANGUL: &str = "\u{D55C}\u{AE00}";

    #[test]
    fn aligns_korean_and_empty_cells_by_display_width() {
        let table = format!("Name | Count | Flag\n:---|---:|:---:\n**{HANGUL}**|2|x\n||10||");
        let rows = render(&table, 40);
        assert_eq!(
            rows,
            [
                "| Name | Count | Flag |",
                "+------+-------+------+",
                &format!("| {HANGUL} |     2 |  x   |"),
                "|      |    10 |      |",
            ]
        );
    }

    #[test]
    fn wraps_quoted_tables_and_stacks_cells_when_too_narrow() {
        let table = format!("> | Name | Detail |\n> |---|---|\n> | {HANGUL} | abcdefghijklmnop |");
        for columns in [8, 13, 20, 60] {
            let rows = render(&table, columns);
            assert!(rows.iter().all(|s| width(s) <= columns));
            assert!(rows.iter().all(|s| s.starts_with('>')));
            let content = rows.concat();
            let ascii: String = content.chars().filter(char::is_ascii_alphabetic).collect();
            assert!(ascii.ends_with("abcdefghijklmnop"));
            assert_eq!(
                content
                    .chars()
                    .filter(|c| !c.is_ascii())
                    .collect::<String>(),
                HANGUL
            );
            assert!(!rows.concat().contains("|---|"));
        }
    }

    #[test]
    fn keeps_code_literal_and_wraps_long_graphemes_without_clipping() {
        let code = "    **x**\n\n    [a](b)  ";
        let text = format!("```rust\n{code}\n```");
        assert!(render(&text, 40).join("\n").contains(code));
        let long = format!("{HANGUL}e\u{301}").repeat(100);
        assert_eq!(render(&long, 5).concat(), long);
        let rows = render(&format!("```\n{long}\n```"), 5);
        assert!(rows.iter().all(|s| width(s) <= 5));
        assert!(rows.concat().contains(&long));
        assert!(!rows.iter().any(|s| s.starts_with('\u{301}')));
    }

    #[test]
    fn prints_link_targets_once_and_preserves_image_descriptions() {
        let link = "[**docs**](https://example.org) ![photo](img.png) https://example.org";
        assert_eq!(
            render(link, 80),
            ["docs (https://example.org) photo (img.png) https://example.org"]
        );
        assert_eq!(render("www.example.org", 40), ["www.example.org"]);
    }

    #[test]
    fn never_discards_unexpected_table_cells() {
        for row in ["|a|b|tail|", "a|b|tail", "||b|tail|", "> |a|b|tail|"] {
            let quote = if row.starts_with('>') { "> " } else { "" };
            let text = format!("{quote}a|b\n{quote}---|---\n{row}");
            assert!(render(&text, 40).concat().contains("tail"));
        }
        let escaped = "|A|B|\n|-|-|\n|a\\|b|c|";
        assert_eq!(render(escaped, 40).last().unwrap(), "| a|b | c |");
    }

    #[test]
    fn escapes_raw_and_decoded_controls_in_every_row() {
        let text = "hi \x1b]8;;x\x07 &#27;[2J [x](a&#27;b)\n\n|x|y|\n|-|-|\n|&#10;a|&#27;x|\n\n```\n\x1b[31mcode\n```";
        let rows = render(text, 80);
        assert!(rows.iter().all(|s| !s.contains(char::is_control)));
        let displayed = rows.join("\n");
        assert!(!displayed.contains("&#27;"));
        for part in ["[2J", "code", "]8;;x"] {
            assert!(displayed.contains(part));
        }
    }

    #[test]
    fn leaves_actions_and_expressions_inert() {
        let content = "<button onpress={send('go')}>Run</button>\n\n{#if false}\nfirst {3+4}\n{:else}\nsecond\n{/if}";
        let display = render(content, 80).join("\n");
        for part in ["Run", "first", "{3+4}", "second"] {
            assert!(display.contains(part));
        }
        assert_eq!(render("[ready]{.green}", 80), ["ready"]);
    }

    #[test]
    fn renders_blocks_and_tasks_without_losing_context() {
        let text = "## **Title**\n\n- [x] done\n- [ ] later\n\n> line  \n> break";
        assert_eq!(
            render(text, 30),
            [
                "Title",
                "",
                "[x] done",
                "[ ] later",
                "",
                "> line",
                "> break"
            ]
        );
    }

    #[test]
    fn survives_incomplete_markdown_and_deep_nesting() {
        for text in [
            "[broken](path",
            "```rust\nbroken",
            "| broken | x |\n| --- |",
        ] {
            assert!(render(text, 0).concat().contains("broken"));
        }
        let deep = format!("{}inside{}", "*".repeat(10000), "*".repeat(10000));
        for text in [deep, format!("{}inside", "> ".repeat(10000))] {
            assert!(render(&text, 20).concat().contains("inside"));
        }
    }
}
