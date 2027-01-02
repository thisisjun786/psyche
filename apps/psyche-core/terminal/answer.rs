// SPDX-License-Identifier: AGPL-3.0-only

//! Read-only answer layout adapted from Localix CLI's Markdown and table renderers.

use crate::editor::{printable, width};
use crate::markdown::{self, Kind, Node};
use crate::style::{Ink, Line};
use pulldown_cmark::Alignment;

pub(crate) fn render(text: &str, columns: usize) -> Vec<Line> {
    let columns = columns.max(1);
    match markdown::parse(text) {
        Some(doc) if !doc.children.is_empty() && !surplus_cells(text) => {
            block(&doc, columns, Ink::Text)
        }
        _ => Line::new(Ink::Text, printable(text)).wrap(columns),
    }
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

fn block(node: &Node, columns: usize, ink: Ink) -> Vec<Line> {
    match &node.kind {
        Kind::Paragraph => inline(node, ink).wrap(columns),
        Kind::Heading => inline(node, Ink::Mark).wrap(columns),
        Kind::Rule => vec![Line::new(Ink::Muted, "-".repeat(columns.min(40)))],
        Kind::Table(aligns) => table(node, aligns, columns, ink),
        Kind::Code { info, text } => {
            let diff = info.split_ascii_whitespace().next() == Some("diff");
            let mut code = Line::new(Ink::Muted, format!("```{info}\n"));
            for line in text.split_inclusive('\n') {
                code.push(if diff { diff_ink(line) } else { ink }, line);
            }
            code.push(Ink::Muted, "```");
            code.map(printable).wrap(columns)
        }
        Kind::Literal(text) => {
            let text = text.strip_suffix('\n').unwrap_or(text);
            Line::new(ink, printable(text)).wrap(columns)
        }
        _ => blocks(node, columns, ink),
    }
}

/// The ink of one line of a unified diff.
pub(crate) fn diff_ink(line: &str) -> Ink {
    match line.as_bytes().first() {
        Some(b'+') => Ink::Added,
        Some(b'-') => Ink::Failed,
        _ => Ink::Muted,
    }
}

fn blocks(parent: &Node, columns: usize, ink: Ink) -> Vec<Line> {
    let mut out = Vec::new();
    let kind = &parent.kind;
    let quote = *kind == Kind::Quote;
    let ink = if quote { Ink::Muted } else { ink };
    let tight = matches!(kind, Kind::List { tight: true, .. } | Kind::Item(_));
    for (index, child) in parent.children.iter().enumerate() {
        if index > 0 && !tight {
            out.push(Line::new(Ink::Muted, if quote { ">" } else { "" }));
        }
        let mut marker = match kind {
            Kind::Quote => "> ".into(),
            Kind::Footnotes => format!("[{}] ", index + 1),
            Kind::List {
                start: Some(start), ..
            } => format!("{}. ", start + index as u64),
            _ => String::new(),
        };
        match child.kind {
            Kind::Item(Some(true)) => marker.push_str("[x] "),
            Kind::Item(Some(false)) => marker.push_str("[ ] "),
            Kind::Item(_) if marker.is_empty() => marker.push_str("- "),
            _ => {}
        }
        if marker.len() > columns.saturating_sub(2) {
            out.extend(Line::new(Ink::Muted, marker.trim_end()).wrap(columns));
            marker.clear();
        }
        let rows = block(child, columns - marker.len(), ink);
        if rows.is_empty() && !marker.is_empty() {
            out.push(Line::new(Ink::Muted, marker.trim_end()));
        }
        let pad = " ".repeat(marker.len());
        for (i, row) in rows.iter().enumerate() {
            let mut prefix: &str = if quote || i == 0 { &marker } else { &pad };
            if row.is_empty() {
                prefix = prefix.trim_end();
            }
            let prefix = Line::new(Ink::Muted, prefix);
            // The rest of a wrapped line stands below its mark, which it has once.
            let goes_on = i > 0 && rows[i - 1].soft.is_some();
            out.push(if goes_on {
                Line::after(prefix, row)
            } else {
                let mut line = prefix;
                line.append(row);
                line.soft = row.soft;
                line
            });
        }
    }
    out
}

fn inline(node: &Node, ink: Ink) -> Line {
    fn append(node: &Node, line: &mut Line, ink: Ink) {
        let start = line.text().len();
        let mut inner = ink;
        match &node.kind {
            Kind::Strong => inner = Ink::Mark,
            Kind::Strike => line.push(ink, "~~"),
            Kind::Text(own) => line.push(ink, own),
            Kind::Verbatim(own) => line.push(Ink::Accent, own),
            _ => {}
        }
        for child in &node.children {
            append(child, line, inner);
        }
        match &node.kind {
            Kind::Strike => line.push(ink, "~~"),
            Kind::Link { dest, title } => {
                for extra in [dest, title] {
                    let label = &line.text()[start..];
                    let bare =
                        label.starts_with("www.") && extra.strip_prefix("http://") == Some(label);
                    if !extra.is_empty() && label != extra && !bare {
                        line.push(Ink::Muted, &format!(" ({extra})"));
                    }
                }
            }
            _ => {}
        }
    }
    let mut line = Line::default();
    append(node, &mut line, ink);
    // Entities in text and destinations can decode into terminal controls.
    line.map(printable)
}

fn table(node: &Node, align: &[Alignment], columns: usize, ink: Ink) -> Vec<Line> {
    let count = align.len();
    let row = |(index, row): (usize, &Node)| {
        let ink = if index == 0 { Ink::Mark } else { ink };
        let cell = |cell| inline(cell, ink).map(|text| text.replace(['\n', '\t'], " "));
        row.children.iter().map(cell).collect::<Vec<_>>()
    };
    let rows: Vec<_> = node.children.iter().enumerate().map(row).collect();
    let mut out = Vec::new();
    // Two display cells per column leave room for a Hangul syllable.
    if count == 0 || columns < count * 5 + 1 || rows.iter().any(|r| r.len() != count) {
        let mut stacked = Line::default();
        for (index, row) in rows.iter().enumerate() {
            for (n, cell) in row.iter().enumerate() {
                let gap = match (index, n) {
                    (0, 0) => "",
                    (_, 0) => "\n\n",
                    _ => "\n",
                };
                stacked.push(ink, gap);
                stacked.append(cell);
            }
        }
        return stacked.wrap(columns);
    }

    let sizes = widths(&rows, count, columns - count * 3 - 1);
    let mut rule = String::from("+");
    for size in &sizes {
        rule.push_str(&"-".repeat(size + 2));
        rule.push('+');
    }
    let rule = Line::new(Ink::Muted, rule);
    let lay = |row: Vec<Line>| {
        row.iter()
            .zip(&sizes)
            .map(|(s, &n)| s.wrap_words(n))
            .collect()
    };
    let laid: Vec<Vec<_>> = rows.into_iter().map(lay).collect();
    // Separate body rows when at least half of them run to three lines.
    let last = laid.len().saturating_sub(1);
    let tall = |r: &&Vec<Vec<Line>>| r.iter().any(|cell| cell.len() >= 3);
    let ruled = laid.iter().skip(1).filter(tall).count() * 2 >= last;
    let blank = Line::default();
    for (index, row) in laid.iter().enumerate() {
        for line in 0..row.iter().map(Vec::len).max().unwrap_or(1).max(1) {
            let mut rendered = Line::new(Ink::Muted, "|");
            for ((cell, size), align) in row.iter().zip(&sizes).zip(align) {
                let text = cell.get(line).unwrap_or(&blank);
                let pad = size.saturating_sub(text.width());
                let left = match align {
                    Alignment::Right => pad,
                    Alignment::Center => pad / 2,
                    _ => 0,
                };
                rendered.push(Ink::Muted, &" ".repeat(left + 1));
                rendered.append(text);
                rendered.push(Ink::Muted, &" ".repeat(pad - left + 1));
                rendered.push(Ink::Muted, "|");
            }
            out.push(rendered);
        }
        if index == 0 || (index < last && ruled) {
            out.push(rule.clone());
        }
    }
    out
}

// Start with each column's longest word, held to an equal share when the longest
// words do not all fit. Then distribute spare space in proportion to how much of each widest cell still needs it.
fn widths(rows: &[Vec<Line>], count: usize, budget: usize) -> Vec<usize> {
    let mut most = vec![1; count];
    let mut least = vec![1; count];
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            most[i] = most[i].max(cell.width());
            let word = cell.text().split(' ').map(width).max().unwrap_or(0);
            least[i] = least[i].max(word);
        }
    }
    let total = most.iter().sum::<usize>();
    if total <= budget {
        return most;
    }
    if least.iter().sum::<usize>() > budget {
        for size in &mut least {
            *size = (*size).min(budget / count);
        }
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
    use crate::{
        editor::width,
        style::{Ink, Line, plain},
    };

    const HANGUL: &str = "\u{D55C}\u{AE00}";

    fn render(text: &str, columns: usize) -> Vec<String> {
        plain(&super::render(text, columns))
    }

    #[test]
    fn marks_structure_with_ink_and_leaves_the_body_plain() {
        use Ink::*;
        let text = "# Top\n\na **b** `c`\n\n> q\n\n```diff\n@@\n-x\n+y\n```\n\n|H|\n|-|\n|v|";
        let line = Line::new;
        assert_eq!(
            super::render(text, 40),
            [
                line(Mark, "Top"),
                Line::default(),
                line(Text, "a ")
                    .with(Mark, "b")
                    .with(Text, " ")
                    .with(Accent, "c"),
                Line::default(),
                line(Muted, "> q"),
                Line::default(),
                line(Muted, "```diff"),
                line(Muted, "@@"),
                line(Failed, "-x"),
                line(Added, "+y"),
                line(Muted, "```"),
                Line::default(),
                line(Muted, "| ").with(Mark, "H").with(Muted, " |"),
                line(Muted, "+---+"),
                line(Muted, "| ").with(Text, "v").with(Muted, " |"),
            ]
        );
    }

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
    fn wraps_table_cells_between_words_with_every_border_in_line() {
        let table = "|\u{d56d}\u{baa9}|Tools|\u{c124}\u{ba85}|\n|-|:-:|-:|\n\
            |**\u{201c}\u{c5d4}\u{c9c4}\u{201d}**\u{c740}|Accelerators Mac Goals T3|\
            \u{cf54}\u{c5b4}\u{ac00} \u{d655}\u{c815}\u{d55c}\u{b2e4} Accelerators and Goals on Mac|\n\
            |T3 Code|`Goals` \u{d55c}\u{ae00} Mac|e\u{301} \u{1112}\u{1161}\u{11ab} \u{b05d}|";
        let words = |text: &str| {
            let words = text.split([' ', '|']).filter(|word| !word.is_empty());
            words.map(str::to_owned).collect::<Vec<_>>()
        };
        let whole = words(&render(table, 200).join(" "));
        for columns in 44..120 {
            let rows = render(table, columns);
            let edges = |row: &str| {
                let edge = |(at, _): (usize, &str)| width(&row[..at]);
                row.match_indices(['|', '+']).map(edge).collect::<Vec<_>>()
            };
            assert_eq!(edges(&rows[0]).len(), 4);
            for row in &rows {
                assert_eq!(edges(row), edges(&rows[0]), "{columns}: {row}");
                assert_eq!(width(row), width(&rows[0]), "{columns}: {row}");
                assert!(width(row) <= columns, "{columns}: {row}");
                for word in words(row).iter().filter(|word| !word.starts_with('+')) {
                    assert!(whole.contains(word), "{columns}: {word} in {row}");
                }
            }
        }
    }

    #[test]
    fn breaks_a_word_only_when_it_is_wider_than_its_column() {
        // Spaces inside code stay when the cell fits.
        shows("|a|\n|-:|\n|`  b  `|", &["|   a |", "+-----+", "|  b  |"]);
        assert_eq!(
            render("|a|\n|-|\n|to abcdefghij on Mac|", 10),
            [
                "| a      |",
                "+--------+",
                "| to     |",
                "| abcdef |",
                "| ghij   |",
                "| on Mac |",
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

    #[track_caller]
    fn shows(text: &str, rows: &[&str]) {
        assert_eq!(render(text, 80), rows, "{text}");
    }

    #[test]
    fn lays_out_every_block() {
        shows(
            "Setext\n===\n\nTwo\nlines\\\nbroken\n\n***\n\n<b>raw</b>\n\n<div>\n  x\n</div>",
            &[
                "Setext",
                "",
                "Two lines",
                "broken",
                "",
                &"-".repeat(40),
                "",
                "<b>raw</b>",
                "",
                "<div>",
                "  x",
                "</div>",
            ],
        );
        shows("~~~rs x\na\n~~~", &["```rs x", "a", "```"]);
        shows("    a\n\n      b", &["```", "a", "", "  b", "```"]);
        shows("```\ncut off", &["```", "cut off", "```"]);
        shows("> a\n>\n> > b", &["> a", ">", "> > b"]);
    }

    #[test]
    fn spaces_tight_and_loose_lists_apart() {
        shows(
            "3. a\n   - b\n   - c\n4. d",
            &["3. a", "   - b", "   - c", "4. d"],
        );
        shows("- a\n\n- b", &["- a", "", "- b"]);
        shows(
            "- a\n  - b\n\n  - c\n- d",
            &["- a", "  - b", "", "  - c", "- d"],
        );
        shows("> - a\n>\n> - b", &["> - a", ">", "> - b"]);
        shows("- a\n  > b\n  >\n- c", &["- a", "  > b", "- c"]);
        shows(
            "- ```\n  a\n  ```\n\n-\n- [X] b",
            &["- ```", "  a", "  ```", "", "-", "", "[x] b"],
        );
    }

    #[test]
    fn numbers_footnotes_in_reading_order() {
        shows(
            "x[^b] y[^A][^b] z[^none]\n[^a]: first\n\n    more\n[^b]: see[^c]\n[^c]: last\n[^d]: unused",
            &[
                "x[1] y[2][1] z[^none]",
                "",
                "[1] see[3]",
                "",
                "[2] first",
                "",
                "    more",
                "",
                "[3] last",
            ],
        );
        shows("> a[^1]\n> [^1]: b", &["> a[1]", "", "[1] b"]);
        shows("- a[^1]\n  [^1]: b\n- c", &["- a[1]", "- c", "", "[1] b"]);
        // A bracket right after a reference does not hide the footnote.
        shows(
            "a[^1][b] c[^1](d)\n\n[^1]: e",
            &["a[1][b] c[1](d)", "", "[1] e"],
        );
    }

    #[test]
    fn keeps_inline_text_and_drops_its_marks() {
        shows(
            "*a* **b** ~~c~~ `d  *e*` &amp; \\*f\\*",
            &["a b ~~c~~ d  *e* & *f*"],
        );
        shows("- `a\n  b`", &["- a b"]);
        shows(
            "<me@example.com> [t](u \"v\")",
            &["me@example.com (mailto:me@example.com) t (u) (v)"],
        );
        let links = "https://x.org/*/a/*/b www.x.org/_c_/d (https://x.org/~~e~~/f)";
        shows(links, &[links]);
        shows("HTTPS://x.org/_a_/b", &["HTTPS://x.org/_a_/b"]);
        shows("**https://x.org**", &["https://x.org"]);
    }

    #[test]
    fn reads_bold_between_punctuation_and_a_korean_word() {
        use Ink::*;
        for (open, words, close, after) in [
            (
                "\u{201c}",
                "\u{c5d4}\u{c9c4}\u{c774} \u{c81c}\u{c548}\u{d558}\u{ace0}, \u{cf54}\u{c5b4}\u{ac00} \u{d655}\u{c815}\u{d55c}\u{b2e4}",
                "\u{201d}",
                "\u{c785}\u{b2c8}\u{b2e4}",
            ),
            ("\"", "test", "\"", "\u{c785}\u{b2c8}\u{b2e4}"),
            ("'", "hello", "'", "\u{c758}"),
            ("(", "\u{c911}\u{c694}", ")", "\u{d55c}"),
            (
                "\u{300c}",
                "\u{d504}\u{c2dc}\u{cf00}",
                "\u{300d}",
                "\u{b294}",
            ),
            ("[", "a", "]", "\u{c744}"),
            ("<", "1", ">", "\u{c640}"),
            ("", "85", "%", "\u{c758}"),
        ] {
            let bold = format!("{open}{words}{close}");
            let line = Line::new(Mark, &bold).with(Text, after);
            assert_eq!(super::render(&format!("**{bold}**{after}"), 80), [line]);
            let line = Line::new(Text, HANGUL).with(Mark, &bold).with(Text, after);
            let text = format!("{HANGUL}**{bold}**{after}");
            assert_eq!(super::render(&text, 80), [line], "{text}");
            let text = format!("- a\n- ***{bold}***{after}\n\n# **{bold}**{after}");
            assert!(!render(&text, 80).concat().contains('*'), "{text}");
        }
        // Each pair stays its own, and code or a link may stand inside.
        let line = Line::new(Mark, "(a)")
            .with(Text, "\u{c640} ")
            .with(Mark, "b")
            .with(Text, "\u{ace0}")
            .with(Mark, "'c'")
            .with(Text, "\u{b3c4}");
        let text = "**(a)**\u{c640} **b**\u{ace0}**'c'**\u{b3c4}";
        assert_eq!(super::render(text, 80), [line]);
        let line = Line::new(Accent, "x").with(Text, "\u{b294}");
        assert_eq!(super::render("**`x`**\u{b294}", 80), [line]);
        shows(
            "*\u{201c}a\u{201d}*\u{b294}",
            &["\u{201c}a\u{201d}\u{b294}"],
        );
        shows("**[a](u)**\u{b294}", &["a (u)\u{b294}"]);
        for text in ["**_a_**\u{b294}", "\u{ae00}**_a_**\u{b294}"] {
            let shown = render(text, 80).concat();
            assert_eq!(shown, text.replace(['*', '_'], ""));
        }
        shows("**~~a~~**\u{b294}", &["~~a~~\u{b294}"]);
        shows("[1]**(a)**\u{b294}", &["[1](a)\u{b294}"]);
        shows(
            "|**(a)**\u{b294}|\n|-|\n|b|",
            &["| (a)\u{b294} |", "+-------+", "| b     |"],
        );
    }

    #[test]
    fn keeps_stars_in_code_and_plain_korean_text() {
        let text = "**\u{201c}code\u{201d}**\u{c785}\u{b2c8}\u{b2e4}";
        assert_eq!(
            super::render(&format!("`{text}`"), 80),
            [Line::new(Ink::Accent, text)]
        );
        for fence in ["```", "~~~"] {
            shows(&format!("{fence}\n{text}\n{fence}"), &["```", text, "```"]);
        }
        shows(&format!("    {text}"), &["```", text, "```"]);
        for text in [
            "src/*\u{c640} lib/*\u{b97c}",
            "src/**\u{c640} lib/**\u{b97c}",
            "[a-z]*\u{c640} [0-9]*\u{b97c}",
            "\u{ac12}*(\u{c218})*\u{d55c}",
            "**(a)\u{b294}",
            "(a)**\u{b294}",
        ] {
            shows(text, &[text]);
        }
        let escaped = "\\*\\*(a)\\*\\*\u{b294}";
        shows(escaped, &["**(a)**\u{b294}"]);
        shows("**(a)\n\nb)**\u{b294}", &["**(a)", "", "b)**\u{b294}"]);
    }

    #[test]
    fn aligns_tables_with_inline_marks_and_missing_cells() {
        shows(
            "|a|b|c|\n|:-:|--:|---|\n|*wide*|[ok]{.green}|`x\\|y`|\n|z|",
            &[
                "|  a   |  b | c   |",
                "+------+----+-----+",
                "| wide | ok | x|y |",
                "|  z   |    |     |",
            ],
        );
    }

    #[test]
    fn strips_only_color_markers() {
        shows(
            "[**a** [b]{.red}]{.blue .mark} [c]{color=\"teal\"} [d]{gray}",
            &["a b c d"],
        );
        shows("> [two\n> lines]{.pink}", &["> two lines"]);
        shows("[- x]{.red}", &["- x"]);
        for text in [
            "[a]{.other}",
            "[a]{color=plum}",
            "[a]{.red onclick=go()",
            "[a]{}",
        ] {
            shows(text, &[text]);
        }
        shows("`[a]{.red}` \\[b]{.red}", &["[a]{.red} [b]{.red}"]);
        shows("[a `]{.red}` b", &["[a ]{.red} b"]);
        // Logic and reply forms turn every extension off.
        shows("[a]{.red} $b$ {#if x}", &["[a]{.red} $b$ {#if x}"]);
        shows("> [!NOTE]\n> [a]{.red}", &["> [!NOTE] [a]{.red}"]);
    }

    #[test]
    fn tells_formulas_from_prices_and_variables() {
        shows(
            "$x_1$ and $$y$$ and $2 + 2 = 4$",
            &["x_1 and y and 2 + 2 = 4"],
        );
        for text in [
            "from $5 to $10, or $5-$10",
            "$HOME/bin:$PATH and US$5 or US$6",
            "$5]{.red}$5]{.red}",
        ] {
            shows(text, &[text]);
        }
        shows(
            "See\n$$\na\n+ b\n= c\n$$\nend",
            &["See", "", "a", "+ b", "= c", "", "end"],
        );
        shows("1. $$\n   x\n   $$\n2. y", &["1. x", "2. y"]);
        shows("```math\nx *y*\n```", &["x *y*"]);
        shows(
            "$$\na\n~~~~~~~\n+ b\n$$\nc",
            &["a", "~~~~~~~", "+ b", "", "c"],
        );
        shows("```sh\n$$\n```", &["```sh", "$$", "```"]);
    }

    #[test]
    fn shows_the_source_of_nesting_past_the_limit() {
        // A paragraph and its text sit inside the quotes.
        let nested = |depth: usize| format!("{}*x*", "> ".repeat(depth));
        assert!(render(&nested(44), 200)[0].ends_with("> x"));
        assert_eq!(render(&nested(45), 200), [nested(45)]);
    }

    #[test]
    fn reads_windows_line_endings_like_any_other() {
        for text in [
            "`a\nb` c\\\nd  \ne",
            "```sh\na\n\nb\n```\n\n    c\n    d",
            "$$\na\n+ b\n$$\n\n$x\ny$",
            "- a\n\n- b\n  > c\n\n<div>\nd\n</div>",
            "|a|b|\n|-|-|\n|c|d|\n\ne[^1]\n[^1]: f",
        ] {
            assert_eq!(render(&text.replace('\n', "\r\n"), 80), render(text, 80));
        }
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
