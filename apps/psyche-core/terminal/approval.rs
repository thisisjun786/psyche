// SPDX-License-Identifier: AGPL-3.0-only
//! A page must reach the screen before the next page or choice is available.
use crate::{
    editor::{Editor, printable, review_lines},
    keys::{self, Edit},
    style::{Ink, Line, keys as hint},
};
use crossterm::event::KeyCode;
use psys::protocol::{QuestionReason, file_edit_preview};
use std::{
    io,
    time::{Duration, Instant},
};

// A queued key may arrive after an idle notification but before the screen
// has actually replaced the waiting message with the permission controls.
pub enum ReviewKeys {
    WaitingUntil(Instant),
    Repainting,
    ReadySince(Instant),
}

impl ReviewKeys {
    const QUIET: Duration = Duration::from_millis(250);

    /// Draw a frame with a question in it. The hints can be on the screen before
    /// `draw` returns, so a key that answers them counts from just before it.
    /// What is `fresh` has to be seen first, so its wait starts after it.
    pub fn paint(&mut self, fresh: bool, draw: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let before = Instant::now();
        draw()?;
        self.painted(fresh, if fresh { Instant::now() } else { before });
        Ok(())
    }

    fn painted(&mut self, fresh: bool, now: Instant) {
        if fresh {
            *self = Self::WaitingUntil(now + Self::QUIET);
        } else if matches!(self, Self::Repainting) {
            *self = Self::ReadySince(now);
        }
    }

    pub fn idle(&mut self, since: Instant) -> bool {
        if matches!(self, Self::WaitingUntil(deadline) if since >= *deadline) {
            *self = Self::Repainting;
            return true;
        }
        false
    }

    pub fn accepts(&mut self, read_at: Instant) -> bool {
        match self {
            Self::ReadySince(shown) if read_at >= *shown => true,
            Self::ReadySince(shown) => {
                // More keys may still be buffered behind this one in the terminal.
                *self = Self::WaitingUntil(*shown + Self::QUIET);
                false
            }
            Self::Repainting => false,
            Self::WaitingUntil(deadline) => {
                *deadline = (*deadline).max(read_at + Self::QUIET);
                false
            }
        }
    }
}

/// The cells left free on each side of the proposal.
const MARGIN: usize = 2;

enum Choice {
    Refuse,
    Allow,
    Explain(Editor),
}

pub struct Question {
    /// The proposal's lines before wrapping.
    text: Vec<(Ink, String)>,
    reason: QuestionReason,
    reversible: bool,
    size: (usize, usize),
    lines: Vec<Line>,
    offset: usize,
    painted: bool,
    choice: Choice,
    pub cursor: Option<(usize, usize)>,
    pub too_large: bool,
}

fn indented(ink: Ink, text: &str) -> Line {
    Line::new(ink, " ".repeat(MARGIN)).with(ink, text)
}

fn heading(text: &str, cols: usize) -> Line {
    let line = Line::new(Ink::Waiting, format!("( ! {text} )"));
    if line.width() <= cols {
        line
    } else {
        Line::new(Ink::Waiting, text)
    }
}

impl Question {
    pub fn new(tool: &str, arguments: &str, reason: QuestionReason, reversible: bool) -> Self {
        let undo = if reversible {
            "Reversible. An inverse edit may work."
        } else {
            "Irreversible. Core knows no undo."
        };
        let mut parts: Vec<(Ink, String)> =
            vec![(Ink::Text, undo.to_owned()), (Ink::Mark, tool.to_owned())];
        let mut raw = Ink::Mark;
        if let Some(preview) = file_edit_preview(tool, arguments) {
            // The preview quotes file names and text, so each line is its own.
            for line in preview.lines() {
                let ink = match line.split(':').next() {
                    Some("Lose") => Ink::Failed,
                    Some("Replace with") => Ink::Added,
                    _ => Ink::Mark,
                };
                parts.push((ink, line.to_owned()));
            }
            raw = Ink::Muted;
        }
        parts.push((raw, arguments.to_owned()));
        let mut text = Vec::new();
        for (ink, part) in parts {
            let mut shown = String::new();
            // Invisible joiners and unusual spaces can distinguish two file names.
            for c in printable(&part).chars() {
                if c == '\t' {
                    shown.push_str("\\t");
                } else if c != '\n'
                    && c != ' '
                    && (c.is_whitespace() || unicode_width::UnicodeWidthChar::width(c) == Some(0))
                {
                    shown.extend(c.escape_unicode());
                } else {
                    shown.push(c);
                }
            }
            text.extend(shown.split('\n').map(|line| (ink, line.to_owned())));
        }
        Self {
            text,
            reason,
            reversible,
            size: (0, 0),
            lines: Vec::new(),
            offset: 0,
            painted: false,
            choice: Choice::Refuse,
            cursor: None,
            too_large: false,
        }
    }

    pub fn restart(&mut self) {
        self.size = (0, 0);
        self.too_large = false;
        self.choice = Choice::Refuse;
        self.painted = false;
    }

    pub fn fresh(&self, cols: usize, height: usize) -> bool {
        // Resizing an open refusal editor cannot enable approval. Keep
        // accepting its input even while the text reflows.
        if matches!(self.choice, Choice::Explain(_)) {
            return false;
        }
        self.size != (cols, height)
            || (!self.painted && self.offset == self.last() && cols >= 38 && height >= 4)
    }

    fn page(&self) -> usize {
        self.size.1.saturating_sub(3)
    }

    fn last(&self) -> usize {
        self.lines.len().saturating_sub(self.page())
    }

    /// The panel, a full-width band no taller than the screen.
    pub fn rows(&mut self, cols: usize, height: usize) -> Vec<Line> {
        let rows = self.panel(cols, height);
        rows.iter().map(|row| row.band(cols)).collect()
    }

    fn panel(&mut self, cols: usize, height: usize) -> Vec<Line> {
        self.cursor = None;
        if self.size != (cols, height) {
            self.size = (cols, height);
            self.offset = 0;
            if matches!(self.choice, Choice::Allow) {
                self.choice = Choice::Refuse;
            }
            let room = cols.saturating_sub(MARGIN * 2).max(1);
            self.lines = Vec::new();
            for (ink, text) in &self.text {
                let rows = review_lines(text, room).into_iter();
                self.lines.extend(rows.map(|row| indented(*ink, &row)));
            }
        }
        if height < 4 || cols < 38 {
            self.painted = false;
            return vec![Line::new(Ink::Waiting, "Enlarge to review. Esc to refuse.")];
        }
        self.painted = true;
        let hints = |pairs: &[(&str, &str)]| {
            let mut line = indented(Ink::Muted, "");
            line.append(&hint(pairs, cols - MARGIN));
            line
        };
        if let Choice::Explain(editor) = &self.choice {
            let room = cols - MARGIN * 2;
            let layout = editor.layout(room);
            let start = (layout.row + 1).saturating_sub(self.page());
            self.cursor = Some((layout.column + MARGIN, layout.row - start + 1));
            let mut rows = vec![heading("Refusal reason, optional", cols)];
            rows.extend((start..layout.rows.len()).take(self.page()).map(|n| {
                let mut line = indented(Ink::Text, "");
                line.append(&layout.line(n, room));
                line
            }));
            rows.push(if self.too_large {
                indented(Ink::Failed, "Too large. Shorten the reason.")
            } else {
                hints(&[("enter", "refuse with this reason")])
            });
            rows.push(hints(&[("esc", "refuse without a reason")]));
            return rows;
        }
        let (title, choice) = match self.reason {
            QuestionReason::Permission if self.reversible => {
                ("Permission for one reversible action", "Allow once")
            }
            QuestionReason::Permission => ("Permission for one irreversible action", "Allow once"),
            QuestionReason::Unknown => ("Unknown outcome! Retry may repeat it.", "Review retry"),
            QuestionReason::RetryPermission => {
                ("Unknown outcome! Allow may repeat it.", "Allow once")
            }
        };
        let page = self.page();
        let more = self.offset < self.last();
        let mut rows = vec![heading(title, cols)];
        rows.extend(self.lines.iter().skip(self.offset).take(page).cloned());
        let mut choices = indented(Ink::Text, "");
        let allow = matches!(self.choice, Choice::Allow);
        for (name, chosen) in [("Refuse  ", !allow), (choice, allow)] {
            choices.push(Ink::Accent, if chosen { "\u{276f} " } else { "  " });
            choices.push(if chosen { Ink::Mark } else { Ink::Muted }, name);
        }
        if more {
            choices.push(Ink::Waiting, " locked");
        }
        rows.push(choices);
        rows.push(if more {
            let seen = format!("{} of {}", self.offset + page, self.lines.len());
            hints(&[
                ("pgdn", &format!("for more, {seen}")),
                ("r", "reason"),
                ("esc", "refuse"),
            ])
        } else {
            hints(&[
                ("tab", "choose"),
                ("enter", "confirm"),
                ("r", "reason"),
                ("esc", "refuse"),
            ])
        });
        rows
    }

    pub fn note(&mut self) -> Option<&mut Editor> {
        match &mut self.choice {
            Choice::Explain(editor) => Some(editor),
            _ => None,
        }
    }

    /// Change the reason while it is open. Nothing here can answer.
    pub fn edit(&mut self, edit: Edit) {
        let room = self.size.0.saturating_sub(MARGIN * 2);
        if let Choice::Explain(editor) = &mut self.choice
            && self.painted
        {
            self.too_large = false;
            editor.apply(edit, room);
        }
    }

    pub fn key(&mut self, key: KeyCode) -> Option<bool> {
        use KeyCode::*;
        if key == Esc {
            self.choice = Choice::Refuse;
            return Some(false);
        }
        if !self.painted {
            return None;
        }
        if matches!(self.choice, Choice::Explain(_)) {
            self.too_large = false;
            if key == Enter {
                return Some(false);
            }
            if let Some(edit) = keys::edit(key.into()) {
                self.edit(edit);
            }
            return None;
        }
        let before = self.offset;
        match key {
            Char('r') => self.choice = Choice::Explain(Editor::default()),
            Tab if before == self.last() => {
                self.choice = if matches!(self.choice, Choice::Allow) {
                    Choice::Refuse
                } else {
                    Choice::Allow
                };
            }
            Tab => (),
            Up => self.offset = before.saturating_sub(1),
            PageUp => self.offset = before.saturating_sub(self.page()),
            Down => self.offset = (before + 1).min(self.last()),
            PageDown => self.offset = (before + self.page()).min(self.last()),
            Home => self.offset = 0,
            Enter => return Some(matches!(self.choice, Choice::Allow)),
            // A slip or a letter of another keyboard layout is no answer.
            _ => return None,
        }
        if self.offset != before {
            self.choice = Choice::Refuse;
            self.painted = false;
        }
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::plain;
    use crossterm::event::KeyCode::*;

    #[test]
    fn a_delayed_paint_cannot_turn_queued_keys_into_consent() {
        let start = Instant::now();
        let mut keys = ReviewKeys::Repainting;
        keys.painted(true, start);
        assert!(!keys.accepts(start + Duration::from_millis(200)));
        assert!(!keys.idle(start + Duration::from_millis(300)));
        assert!(keys.idle(start + Duration::from_millis(500)));
        let shown = start + Duration::from_secs(1);
        keys.painted(false, shown);
        assert!(!keys.accepts(start + Duration::from_millis(600)));
        assert!(!keys.accepts(shown + Duration::from_millis(1)));
        assert!(keys.idle(shown + Duration::from_millis(300)));
        keys.painted(false, shown + Duration::from_millis(310));
        assert!(keys.accepts(shown + Duration::from_millis(320)));
        keys.painted(true, shown + Duration::from_secs(1));
        assert!(!keys.accepts(shown + Duration::from_secs(1)));
    }

    #[test]
    fn a_key_pressed_as_soon_as_the_hints_are_on_the_screen_counts() {
        let pause = || std::thread::sleep(Duration::from_millis(2));
        let paint = |keys: &mut ReviewKeys, fresh| {
            let before = Instant::now();
            let mut shown = None;
            pause();
            let drawn = keys.paint(fresh, || {
                pause();
                shown = Some(Instant::now());
                // The program gets no time before the person reacts.
                pause();
                Ok(())
            });
            drawn.unwrap();
            (before, shown.unwrap())
        };
        let mut keys = ReviewKeys::Repainting;
        let (_, shown) = paint(&mut keys, false);
        assert!(keys.accepts(shown));
        // A key from before the hints were drawn answers nothing.
        let mut keys = ReviewKeys::Repainting;
        let (before, _) = paint(&mut keys, false);
        assert!(!keys.accepts(before));
        // Neither does one while a new page is being drawn.
        let mut keys = ReviewKeys::Repainting;
        let (_, shown) = paint(&mut keys, true);
        assert!(!keys.accepts(shown));
        assert!(!keys.idle(shown + ReviewKeys::QUIET));
    }

    #[test]
    fn a_question_must_be_painted_before_any_key_can_answer_it() {
        let mut q = Question::new("shell", "echo hello", QuestionReason::Permission, false);
        assert_eq!(q.key(Tab), None);
        assert_eq!(q.key(Enter), None);
        q.rows(60, 8);
        assert_eq!(q.key(Enter), Some(false));
    }

    #[test]
    fn a_key_without_a_meaning_answers_nothing() {
        let mut q = Question::new("shell", "echo hello", QuestionReason::Permission, false);
        q.rows(60, 8);
        q.key(Tab);
        // The letter on the R key of a Korean keyboard, and what a slip hits.
        for key in [
            Char('\u{3131}'),
            Char('x'),
            Char(' '),
            End,
            Left,
            Delete,
            F(5),
        ] {
            assert_eq!(q.key(key), None, "{key:?}");
            assert!(q.note().is_none());
        }
        assert_eq!(q.key(Enter), Some(true), "the choice stays as it was");
        assert_eq!(q.key(Esc), Some(false));
    }

    #[test]
    fn a_tab_in_an_action_is_told_apart_from_spaces() {
        let text = "printf a\tb";
        let mut q = Question::new("shell", text, QuestionReason::Permission, false);
        assert!(plain(&q.rows(60, 8)).concat().contains(r"printf a\tb"));
    }

    #[test]
    fn wide_terminal_defaults_cannot_hide_the_end_of_an_action() {
        let text = format!("{}tail", "\u{2502}".repeat(44));
        let mut q = Question::new("send", &text, QuestionReason::Permission, false);
        let first = q.rows(50, 5);
        assert!(first[first.len() - 2].text().contains("locked"));
        assert!(!q.fresh(50, 5));
        q.key(PageDown);
        assert!(q.fresh(50, 5));
        assert!(plain(&q.rows(50, 5)).concat().contains("tail"));
        assert!(!q.fresh(50, 5));
    }

    #[test]
    fn ambiguous_letters_can_take_two_cells_even_with_a_narrow_width_table() {
        for symbol in ["\u{03b1}", "\u{e9}"] {
            let text = format!("{}; echo TAIL", symbol.repeat(20));
            let mut q = Question::new("shell", &text, QuestionReason::Permission, false);
            assert!(q.rows(50, 5)[3].text().contains("locked"));
            q.key(PageDown);
            let rows = plain(&q.rows(50, 5));
            let shown = rows[1..3].concat().replace(' ', "");
            assert_eq!(shown, text.replace(' ', ""));
        }
    }

    #[test]
    fn every_page_must_be_visible_and_approval_is_never_automatic() {
        let mut q = Question::new("write", &"a".repeat(420), QuestionReason::Unknown, false);
        let rows = q.rows(50, 6);
        assert!(rows[0].text().contains("repeat"));
        q.key(Tab);
        for _ in 0..20 {
            q.key(PageDown);
        }
        assert_eq!(q.key(Enter), None);
        for _ in 0..10 {
            q.rows(50, 6);
            q.key(PageDown);
        }
        q.rows(50, 6);
        assert_eq!(q.key(Enter), Some(false));
        q.key(Tab);
        assert_eq!(q.key(Enter), Some(true));
        q.rows(51, 6);
        assert_eq!(q.key(Enter), Some(false));
    }

    #[test]
    fn invisible_characters_in_paths_are_visible_before_approval() {
        let mut question = Question::new(
            "write",
            "no\u{3164}te.txt",
            QuestionReason::Permission,
            false,
        );
        let text = plain(&question.rows(60, 8)).concat();
        assert!(text.contains(r"no\u{3164}te.txt"));
    }

    #[test]
    fn the_chosen_answer_and_each_side_of_an_edit_stand_out() {
        let edit = r#"{"path":"f","edits":[{"oldText":"a","newText":"b"}]}"#;
        let mut q = Question::new("edit", edit, QuestionReason::Permission, true);
        let rows = q.rows(70, 20);
        let band = |line: Line| line.band(70);
        assert_eq!(
            rows[0],
            band(Line::new(
                Ink::Waiting,
                "( ! Permission for one reversible action )"
            ))
        );
        assert_eq!(rows[3], band(indented(Ink::Mark, r#"File: "f""#)));
        assert_eq!(rows[4], band(indented(Ink::Failed, r#"Lose: "a""#)));
        assert_eq!(rows[5], band(indented(Ink::Added, r#"Replace with: "b""#)));
        assert_eq!(rows[6], band(indented(Ink::Muted, edit)));
        let choices = |refuse, allow, arrows: [&str; 2]| {
            band(
                indented(Ink::Text, "")
                    .with(Ink::Accent, arrows[0])
                    .with(refuse, "Refuse  ")
                    .with(Ink::Accent, arrows[1])
                    .with(allow, "Allow once"),
            )
        };
        assert_eq!(rows[7], choices(Ink::Mark, Ink::Muted, ["\u{276f} ", "  "]));
        assert_eq!(rows.len(), 9, "a short proposal leaves the conversation");
        q.key(Tab);
        let rows = q.rows(70, 20);
        assert_eq!(rows[7], choices(Ink::Muted, Ink::Mark, ["  ", "\u{276f} "]));
    }
}
