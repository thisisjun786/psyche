// SPDX-License-Identifier: AGPL-3.0-only
//! Colored text that still measures, wraps and clips as one plain string.

use crate::editor;
use crossterm::{
    queue,
    style::{
        Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
    },
};
use std::{
    env,
    io::{self, Write},
    ops::Range,
};

/// What a run of text is, never how it looks. [`Theme`] holds the colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ink {
    /// Headings, commands and choices. The only bold ink.
    Mark,
    Text,
    Muted,
    Accent,
    Added,
    Failed,
    Waiting,
    /// Selected text, in reverse. It stands out without any color as well.
    Selected,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Theme {
    /// Indexed by [`Ink`], all but the last.
    inks: [Color; 7],
    tint: Color,
}

const fn rgb(hex: u32) -> Color {
    let [_, r, g, b] = hex.to_be_bytes();
    Color::Rgb { r, g, b }
}

static DARK: Theme = Theme {
    inks: [
        rgb(0xEFE8DA),
        rgb(0xDAD6CD),
        rgb(0xA09A8F),
        rgb(0x8FB0DC),
        rgb(0x9DBB8C),
        rgb(0xE08A78),
        rgb(0xD9B36C),
    ],
    tint: rgb(0x20262F),
};
static LIGHT: Theme = Theme {
    inks: [
        rgb(0x101012),
        rgb(0x2A2A2E),
        rgb(0x615D56),
        rgb(0x2F5D96),
        rgb(0x3F6B2E),
        rgb(0xA8402C),
        rgb(0x80560E),
    ],
    tint: rgb(0xEAF0F8),
};

impl Theme {
    /// `None` means plain text without any styling.
    pub fn from_env() -> Option<&'static Self> {
        let background = env::var("COLORFGBG").ok();
        Self::choose(env::var_os("NO_COLOR").is_some(), background.as_deref())
    }

    fn choose(no_color: bool, colorfgbg: Option<&str>) -> Option<&'static Self> {
        let background = colorfgbg.and_then(|colors| colors.rsplit(';').next());
        match background {
            _ if no_color => None,
            Some("7" | "15") => Some(&LIGHT),
            _ => Some(&DARK),
        }
    }
}

/// One screen row, or text on its way to being wrapped into rows.
#[derive(Clone, Default, Debug)]
pub(crate) struct Line {
    text: String,
    /// Each run's ink and where it ends in `text`.
    runs: Vec<(Ink, usize)>,
    /// Draw on the highlight band. Only cells that hold text or padding get it.
    pub tint: bool,
    /// The next row goes on with the same line of text, after as many spaces as
    /// were left out between them. `None` where the text itself breaks.
    pub soft: Option<usize>,
    /// The bytes at the start that only the layout put there, such as the margin
    /// below a list mark. They are no part of what is copied.
    lead: usize,
}

/// How rows look. What they say when copied makes no difference on the screen.
impl PartialEq for Line {
    fn eq(&self, other: &Self) -> bool {
        (self.tint, &self.text, &self.runs) == (other.tint, &other.text, &other.runs)
    }
}

impl Line {
    pub fn new(ink: Ink, text: impl AsRef<str>) -> Self {
        Self::default().with(ink, text)
    }

    pub fn with(mut self, ink: Ink, text: impl AsRef<str>) -> Self {
        self.push(ink, text.as_ref());
        self
    }

    pub fn push(&mut self, ink: Ink, text: &str) {
        if text.is_empty() {
            return;
        }
        self.text.push_str(text);
        let end = self.text.len();
        match self.runs.last_mut() {
            Some(last) if last.0 == ink => last.1 = end,
            _ => self.runs.push((ink, end)),
        }
    }

    pub fn append(&mut self, other: &Line) {
        for (ink, text) in other.runs() {
            self.push(ink, text);
        }
    }

    /// One row from several parts, a muted `mark` between them.
    pub fn joined(parts: &[Line], mark: &str) -> Self {
        let mut line = Self::default();
        for part in parts.iter().filter(|part| !part.is_empty()) {
            if !line.is_empty() {
                line.push(Ink::Muted, mark);
            }
            line.append(part);
        }
        line
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Put `row` after a `margin` of the layout. What it knows about the next row
    /// stays true.
    pub fn after(margin: Self, row: &Self) -> Self {
        let mut line = margin;
        line.lead = line.text.len() + row.lead;
        line.append(row);
        line.soft = row.soft;
        line
    }

    pub fn lead(&self) -> &str {
        &self.text[..self.lead]
    }

    /// The text without what the layout put before it.
    pub fn words(&self) -> &str {
        &self.text[self.lead..]
    }

    /// Mark these bytes of [`Self::words`].
    pub fn select(&self, range: Range<usize>) -> Self {
        let (from, to) = (self.lead + range.start, self.lead + range.end);
        let mut out = self.slice(0..from);
        out.push(Ink::Selected, &self.text[from..to]);
        out.append(&self.slice(to..self.text.len()));
        out.tint = self.tint;
        out
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn width(&self) -> usize {
        editor::width(&self.text)
    }

    fn runs(&self) -> impl Iterator<Item = (Ink, &str)> {
        let mut start = 0;
        self.runs.iter().map(move |&(ink, end)| {
            let text = &self.text[start..end];
            start = end;
            (ink, text)
        })
    }

    fn slice(&self, range: Range<usize>) -> Self {
        let mut out = Self::default();
        let mut start = 0;
        for &(ink, end) in &self.runs {
            let (from, to) = (start.max(range.start), end.min(range.end));
            if from < to {
                out.push(ink, &self.text[from..to]);
            }
            start = end;
        }
        out
    }

    pub fn map(&self, change: impl Fn(&str) -> String) -> Self {
        let mut out = Self {
            tint: self.tint,
            soft: self.soft,
            ..Self::default()
        };
        for (ink, text) in self.runs() {
            out.push(ink, &change(text));
        }
        // A margin has nothing in it to change.
        out.lead = self.lead.min(out.text.len());
        out
    }

    /// Fit one row, with every control character shown as an escape.
    pub fn clip(&self, columns: usize) -> Self {
        let line = self.map(|text| editor::printable(text).replace('\n', "\\n"));
        let end = editor::clip(&line.text, columns).len();
        Self {
            tint: self.tint,
            soft: self.soft,
            lead: line.lead.min(end),
            ..line.slice(0..end)
        }
    }

    /// Fit one row, with an ellipsis where the rest is cut.
    pub fn shorten(&self, columns: usize) -> Self {
        let whole = self.clip(usize::MAX);
        if whole.width() <= columns {
            return whole;
        }
        let mut line = whole.clip(columns.saturating_sub(1));
        line.push(Ink::Muted, "\u{2026}");
        line
    }

    pub fn wrap(&self, columns: usize) -> Vec<Self> {
        let mut at = 0;
        let rows = editor::wrap(&self.text, columns).into_iter().map(|row| {
            let end = at + row.len();
            let mut line = self.slice(at..end);
            let feeds = self.text[end..].starts_with('\n');
            line.soft = (!feeds && end < self.text.len()).then_some(0);
            at = end + usize::from(feeds);
            line
        });
        rows.collect()
    }

    /// Wrap at spaces, and inside a word only when it is wider than a row.
    pub fn wrap_words(&self, columns: usize) -> Vec<Self> {
        let rows = editor::wrap_words(&self.text, columns);
        let next = rows.iter().skip(1).map(|row| Some(row.start));
        let next = next.chain([None]);
        let line = |(row, next): (&Range<usize>, Option<usize>)| Self {
            soft: next.map(|next| next - row.end),
            ..self.slice(row.clone())
        };
        rows.iter().zip(next).map(line).collect()
    }

    /// Lay the highlight band across `columns`, past the end of the text.
    pub fn band(&self, columns: usize) -> Self {
        let mut line = self.clip(columns);
        line.push(Ink::Text, &" ".repeat(columns - line.width()));
        line.tint = true;
        line
    }

    pub fn draw(&self, theme: Option<&Theme>, out: &mut impl Write) -> io::Result<()> {
        for (ink, text) in self.runs() {
            let text = text.replace('\t', editor::TAB);
            if ink == Ink::Selected {
                queue!(out, SetAttribute(Attribute::Reverse))?;
            }
            let Some(theme) = theme else {
                queue!(out, Print(text))?;
                if ink == Ink::Selected {
                    queue!(out, SetAttribute(Attribute::Reset))?;
                }
                continue;
            };
            let color = match ink {
                Ink::Selected => Ink::Text,
                ink => ink,
            };
            if self.tint {
                queue!(out, SetBackgroundColor(theme.tint))?;
            }
            queue!(out, SetForegroundColor(theme.inks[color as usize]))?;
            if ink == Ink::Mark {
                queue!(out, SetAttribute(Attribute::Bold))?;
            }
            queue!(out, Print(text), ResetColor)?;
        }
        Ok(())
    }
}

/// Key names with what they do. A pair that does not fit is left out whole.
pub(crate) fn keys(pairs: &[(&str, &str)], columns: usize) -> Line {
    let mut line = Line::default();
    for (key, action) in pairs {
        let mut next = line.clone();
        if !next.is_empty() {
            next.push(Ink::Muted, "  ");
        }
        next.push(Ink::Text, key);
        next.push(Ink::Muted, &format!(" {action}"));
        if next.width() <= columns {
            line = next;
        }
    }
    line
}

#[cfg(test)]
impl Line {
    pub fn ink_at_start(&self) -> Option<Ink> {
        self.runs.first().map(|(ink, _)| *ink)
    }

    pub fn selected(&self) -> String {
        let runs = self.runs().filter(|(ink, _)| *ink == Ink::Selected);
        runs.map(|(_, text)| text).collect()
    }
}

#[cfg(test)]
impl PartialEq<&str> for Line {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other
    }
}

#[cfg(test)]
pub(crate) fn plain(lines: &[Line]) -> Vec<String> {
    lines.iter().map(|line| line.text.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const INKS: [Ink; 7] = [
        Ink::Mark,
        Ink::Text,
        Ink::Muted,
        Ink::Accent,
        Ink::Added,
        Ink::Failed,
        Ink::Waiting,
    ];

    fn drawn(theme: Option<&Theme>) -> String {
        // Colors here must not depend on the environment the tests run in.
        crossterm::style::force_color_output(true);
        let mut line = Line::default();
        for ink in INKS {
            line.push(ink, "x");
        }
        let mut out = Vec::new();
        line.band(9).draw(theme, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn each_theme_draws_its_exact_colors_and_resets_after_every_run() {
        // Mark, text, muted, accent, added, failed, waiting, then the tint.
        let dark = [
            "239;232;218",
            "218;214;205",
            "160;154;143",
            "143;176;220",
            "157;187;140",
            "224;138;120",
            "217;179;108",
            "32;38;47",
        ];
        let light = [
            "16;16;18",
            "42;42;46",
            "97;93;86",
            "47;93;150",
            "63;107;46",
            "168;64;44",
            "128;86;14",
            "234;240;248",
        ];
        for (background, colors) in [
            (None, dark),
            (Some("15;0"), dark),
            (Some("default;default"), dark),
            (Some("0;15"), light),
            (Some("0;default;7"), light),
        ] {
            let mut expected = String::new();
            for (n, color) in colors[..7].iter().enumerate() {
                let bold = if n == 0 { "\x1b[1m" } else { "" };
                expected += &format!("\x1b[48;2;{}m\x1b[38;2;{color}m{bold}x\x1b[0m", colors[7]);
            }
            // The band reaches past the text to the full width.
            expected += &format!("\x1b[48;2;{}m\x1b[38;2;{}m  \x1b[0m", colors[7], colors[1]);
            assert_eq!(drawn(Theme::choose(false, background)), expected);
        }
    }

    #[test]
    fn no_color_draws_plain_text_on_any_background() {
        for background in [None, Some("15;0"), Some("0;15")] {
            assert_eq!(drawn(Theme::choose(true, background)), "xxxxxxx  ");
        }
    }

    #[test]
    fn a_selection_is_reversed_with_and_without_colors() {
        let line = Line::new(Ink::Text, "a").with(Ink::Selected, "\u{d55c}");
        let drawn = |theme| {
            let mut out = Vec::new();
            line.draw(theme, &mut out).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert_eq!(drawn(None), "a\x1b[7m\u{d55c}\x1b[0m");
        assert!(drawn(Some(&DARK)).contains("\x1b[7m"));
    }

    #[test]
    fn a_tab_is_drawn_as_spaces_and_stays_a_tab_in_the_text() {
        let line = Line::new(Ink::Text, "\tgo").with(Ink::Selected, "\t");
        for theme in [None, Some(&DARK)] {
            let mut out = Vec::new();
            line.clip(40).draw(theme, &mut out).unwrap();
            let out = String::from_utf8(out).unwrap();
            assert!(
                out.contains("    go") && !out.contains(['\t', '\\']),
                "{out:?}"
            );
        }
        assert_eq!(line.clip(40).text(), "\tgo\t");
        assert_eq!(line.band(12).width(), 12);
    }

    #[test]
    fn styled_text_wraps_and_clips_exactly_like_plain_text() {
        let parts = [
            (Ink::Mark, "\u{d55c}\u{ae00} e"),
            (Ink::Text, "\u{301}👩🏽"),
            (Ink::Accent, "\u{200d}💻\n\n\u{1112}\u{1161}"),
            (Ink::Muted, "\u{11ab}plain \u{ae00}\n"),
        ];
        let mut line = Line::default();
        for (ink, text) in parts {
            line.push(ink, text);
        }
        let ink_at = |line: &Line, at: usize| line.runs.iter().find(|run| at < run.1).unwrap().0;
        for columns in 0..30 {
            let rows = line.wrap(columns);
            assert_eq!(plain(&rows), editor::wrap(line.text(), columns));
            let mut at = 0;
            for row in &rows {
                for (i, c) in row.text.char_indices() {
                    while line.text.as_bytes()[at] == b'\n' {
                        at += 1;
                    }
                    assert_eq!(ink_at(row, i), ink_at(&line, at), "{columns}: {c:?}");
                    at += c.len_utf8();
                }
            }
            let clipped = line.clip(columns);
            assert_eq!(clipped.text(), editor::clip(line.text(), columns));
            assert_eq!(line.band(columns).width(), columns);
        }
    }

    #[test]
    fn a_key_hint_that_does_not_fit_is_left_out_whole() {
        let hints = [("tab", "choose"), ("enter", "confirm"), ("r", "why")];
        assert_eq!(keys(&hints, 25), "tab choose  enter confirm");
        assert_eq!(keys(&hints, 24), "tab choose  r why");
    }
}
