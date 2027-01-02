// SPDX-License-Identifier: AGPL-3.0-only
//! The list of commands beside the composer.
use crate::{
    commands::{Choice, Choices},
    editor::width,
    style::{Ink, Line, keys},
};

/// Commands shown at once, before the row of key hints.
const SHOWN: usize = 10;

#[derive(Default)]
pub struct Menu {
    /// The command the state below belongs to: all of the composer, or the name
    /// that is typed inside a message.
    text: String,
    /// `None` until a key moves the selection.
    moved: Option<usize>,
    /// Hidden by Esc until the composer holds no command.
    dismissed: bool,
    first: usize,
}

impl Menu {
    /// Forget the selection of other text.
    fn follow(&mut self, text: &str) {
        if self.text != text {
            self.text = text.into();
            self.moved = None;
            self.first = 0;
        }
        self.dismissed &= text.starts_with('/');
    }

    pub fn open(&mut self, text: &str, choices: &Choices) -> bool {
        self.follow(text);
        !self.dismissed && !choices.rows.is_empty()
    }

    pub fn dismiss(&mut self) {
        self.dismissed = true;
    }

    pub fn show(&mut self) {
        self.dismissed = false;
    }

    fn selected(&self, choices: &Choices) -> Option<usize> {
        let first = (choices.picks && !choices.usage).then_some(0);
        self.moved.or(first)
    }

    pub fn choice<'a>(&self, choices: &'a Choices) -> Option<&'a Choice> {
        choices.rows.get(self.selected(choices)?)
    }

    pub fn step(&mut self, choices: &Choices, down: bool) {
        let count = choices.rows.len();
        if choices.usage || count == 0 {
            return;
        }
        self.moved = Some(match (self.selected(choices), down) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(at), true) => (at + 1) % count,
            (Some(at), false) => (at + count - 1) % count,
        });
    }

    /// The rows in `cols` columns, at most `room` of them.
    pub fn rows(&mut self, choices: &Choices, cols: usize, room: usize) -> Vec<Line> {
        let count = choices.rows.len();
        if room == 0 {
            return vec![];
        }
        let hints = usize::from(room > 2 && !choices.usage);
        let size = count.min(SHOWN).min(room - hints);
        let selected = self.selected(choices);
        if let Some(at) = selected {
            self.first = self.first.clamp((at + 1).saturating_sub(size), at);
        }
        self.first = self.first.min(count - size);
        let name = |row: &Choice| width(&row.label) + 1 + width(&row.hint);
        let names = choices.rows.iter().map(name).max().unwrap_or(0);
        let names = names.min(cols / 2);
        let shown = choices.rows.iter().enumerate().skip(self.first).take(size);
        let mut rows: Vec<_> = shown
            .map(|(n, row)| {
                let chosen = selected == Some(n);
                let mut line = Line::new(Ink::Accent, if chosen { "\u{276f} " } else { "  " });
                let ink = if chosen { Ink::Mark } else { Ink::Text };
                let hint = Line::new(ink, &row.label).with(Ink::Muted, format!(" {}", row.hint));
                line.append(&shorten(&hint, names));
                let gap = (2 + names + 2).saturating_sub(line.width());
                line.push(Ink::Text, &" ".repeat(gap));
                let ink = if chosen { Ink::Text } else { Ink::Muted };
                let about = Line::new(ink, row.about.replace('\n', " "));
                line.append(&shorten(&about, cols.saturating_sub(line.width() + 1)));
                if chosen { line.band(cols) } else { line }
            })
            .collect();
        if hints > 0 {
            let place = if count > size {
                let at = selected.unwrap_or(self.first) + 1;
                format!("{at}/{count}  ")
            } else {
                String::new()
            };
            let mut line = Line::new(Ink::Muted, format!("  {place}"));
            let room = cols.saturating_sub(line.width());
            let (enter, tab) = match (choices.inline, selected) {
                (true, None) => ("send the message", "choose"),
                (true, Some(_)) => ("use", "next"),
                (false, _) => ("use", "complete"),
            };
            let help = [
                ("up/down", "choose"),
                ("enter", enter),
                ("tab", tab),
                ("esc", "hide"),
            ];
            line.append(&keys(&help, room));
            rows.push(line);
        }
        rows
    }
}

/// Clip with a mark that something is missing.
fn shorten(line: &Line, cols: usize) -> Line {
    const MORE: &str = "...";
    if line.width() <= cols {
        return line.clip(cols);
    }
    let mut short = line.clip(cols.saturating_sub(MORE.len()));
    short.push(Ink::Muted, &MORE[..MORE.len().min(cols)]);
    short
}
