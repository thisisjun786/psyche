// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A page must reach the screen before the next page or choice is available.
use crate::editor::{printable, review_lines};
use crossterm::event::KeyCode;
use psyche_core::protocol::QuestionReason;
use std::time::{Duration, Instant};

// A queued key may arrive after an idle notification but before the screen
// has actually replaced the waiting message with the permission controls.
pub enum ReviewKeys {
    WaitingUntil(Instant),
    Repainting,
    ReadySince(Instant),
}

impl ReviewKeys {
    const QUIET: Duration = Duration::from_millis(250);

    pub fn painted(&mut self, fresh: bool, now: Instant) {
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

pub struct Question {
    text: String,
    reason: QuestionReason,
    size: (usize, usize),
    lines: Vec<String>,
    offset: usize,
    painted: bool,
    allow: bool,
}

impl Question {
    pub fn new(tool: &str, arguments: &str, reason: QuestionReason) -> Self {
        // Invisible joiners and unusual spaces can distinguish two file names.
        let mut text = String::new();
        for c in printable(&format!("{tool}\n{arguments}")).chars() {
            if c != '\n'
                && c != ' '
                && (c.is_whitespace() || unicode_width::UnicodeWidthChar::width(c) == Some(0))
            {
                text.extend(c.escape_unicode());
            } else {
                text.push(c);
            }
        }
        Self {
            text,
            reason,
            size: (0, 0),
            lines: Vec::new(),
            offset: 0,
            painted: false,
            allow: false,
        }
    }

    pub fn restart(&mut self) {
        self.size = (0, 0);
        self.allow = false;
        self.painted = false;
    }

    pub fn fresh(&self, cols: usize, height: usize) -> bool {
        self.size != (cols, height)
            || (!self.painted && self.offset == self.last() && cols >= 38 && height >= 4)
    }

    fn page(&self) -> usize {
        self.size.1.saturating_sub(3)
    }

    fn last(&self) -> usize {
        self.lines.len().saturating_sub(self.page())
    }

    pub fn rows(&mut self, cols: usize, height: usize) -> Vec<String> {
        if self.size != (cols, height) {
            self.size = (cols, height);
            self.offset = 0;
            self.allow = false;
            self.lines = review_lines(&self.text, cols.max(1));
        }
        if height < 4 || cols < 38 {
            self.painted = false;
            return vec!["Enlarge to review. Esc to refuse.".into()];
        }
        let (heading, choice) = match self.reason {
            QuestionReason::Permission => ("Permission for one action", "Allow once"),
            QuestionReason::Unknown => ("Unknown outcome! Retry may repeat it.", "Review retry"),
            QuestionReason::RetryPermission => {
                ("Unknown outcome! Allow may repeat it.", "Allow once")
            }
        };
        let mut rows = vec![heading.to_owned()];
        rows.extend(
            self.lines
                .iter()
                .skip(self.offset)
                .take(self.page())
                .cloned(),
        );
        rows.resize(height - 2, String::new());
        rows.push(if self.offset < self.last() {
            format!(
                "Review {} / {}   PgDn for more",
                self.offset + self.page(),
                self.lines.len()
            )
        } else {
            "Tab to choose. Enter to confirm.".into()
        });
        rows.push(if self.offset < self.last() {
            format!("[ Refuse ]   {choice} locked")
        } else if self.allow {
            format!("  Refuse   [ {choice} ]")
        } else {
            format!("[ Refuse ]   {choice}")
        });
        self.painted = true;
        rows
    }

    pub fn key(&mut self, key: KeyCode) -> Option<bool> {
        use KeyCode::*;
        if key == Esc {
            return Some(false);
        }
        if !self.painted {
            return None;
        }
        let before = self.offset;
        match key {
            Tab if before == self.last() => self.allow = !self.allow,
            Tab => (),
            Up => self.offset = before.saturating_sub(1),
            PageUp => self.offset = before.saturating_sub(self.page()),
            Down => self.offset = (before + 1).min(self.last()),
            PageDown => self.offset = (before + self.page()).min(self.last()),
            Home => self.offset = 0,
            Enter => return Some(self.allow),
            _ => return Some(false),
        }
        if self.offset != before {
            self.allow = false;
            self.painted = false;
        }
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
    fn a_question_must_be_painted_before_any_key_can_answer_it() {
        let mut q = Question::new("shell", "echo hello", QuestionReason::Permission);
        assert_eq!(q.key(Tab), None);
        assert_eq!(q.key(Enter), None);
        q.rows(60, 8);
        assert_eq!(q.key(Enter), Some(false));
    }

    #[test]
    fn wide_terminal_defaults_cannot_hide_the_end_of_an_action() {
        let text = format!("{}tail", "\u{2502}".repeat(44));
        let mut q = Question::new("send", &text, QuestionReason::Permission);
        let first = q.rows(50, 5);
        assert!(first.last().unwrap().contains("locked"));
        assert!(!q.fresh(50, 5));
        q.key(PageDown);
        assert!(q.fresh(50, 5));
        assert!(q.rows(50, 5).join("").contains("tail"));
        assert!(!q.fresh(50, 5));
    }

    #[test]
    fn ambiguous_letters_can_take_two_cells_even_with_a_narrow_width_table() {
        for symbol in ["\u{03b1}", "\u{e9}"] {
            let text = format!("{}; echo TAIL", symbol.repeat(20));
            let mut q = Question::new("shell", &text, QuestionReason::Permission);
            assert!(q.rows(50, 5).last().unwrap().contains("locked"));
            q.key(PageDown);
            let rows = q.rows(50, 5);
            assert_eq!(rows[1..3].concat(), text);
        }
    }

    #[test]
    fn every_page_must_be_visible_and_approval_is_never_automatic() {
        let mut q = Question::new("write", &"a".repeat(420), QuestionReason::Unknown);
        let rows = q.rows(50, 6);
        assert!(rows.join(" ").contains("repeat"));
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
        let mut question = Question::new("write", "no\u{3164}te.txt", QuestionReason::Permission);
        let text = question.rows(60, 8).join("");
        assert!(text.contains(r"no\u{3164}te.txt"));
    }
}
