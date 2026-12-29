// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Only visible messages, public tool outcomes and local status belong here.
use crate::{
    answer,
    editor::{printable, wrap},
};
use psyche_core::protocol::{Outcome, Role};

struct Step {
    call: String,
    tool: String,
    outcome: Option<Outcome>,
}

enum Content {
    Message(Role, String),
    Notice(String),
    Work {
        run: String,
        steps: Vec<Step>,
        folded: bool,
    },
    Stream {
        run: String,
        text: String,
        pending: String,
    },
}

#[derive(Default)]
struct Block {
    rows: Vec<String>,
    // None invalidates the cache on resize or when a step changes.
    width: Option<usize>,
}

impl Block {
    fn render(&mut self, content: &mut Content, cols: usize, expanded: bool) -> &[String] {
        let fresh = self.width != Some(cols);
        self.width = Some(cols);
        if let Content::Stream { text, pending, .. } = content {
            if fresh {
                text.push_str(pending);
                self.rows = wrap(text, cols);
            } else if !pending.is_empty() {
                // Only the last line can still grow, even for a book-length answer.
                text.push_str(pending);
                let mut tail = self.rows.pop().unwrap_or_default();
                tail.push_str(pending);
                self.rows.extend(wrap(&tail, cols));
            }
            pending.clear();
        } else if fresh {
            self.rows = match content {
                Content::Message(Role::Assistant, text) => answer::render(text, cols),
                Content::Message(Role::User, text) => wrap(&format!("> {}", printable(text)), cols),
                Content::Notice(text) => wrap(&printable(text), cols),
                Content::Work { steps, folded, .. } => {
                    let mut rows = Vec::new();
                    if *folded {
                        let hint = if expanded { "fold" } else { "expand" };
                        let unit = if steps.len() == 1 { "step" } else { "steps" };
                        rows.extend(wrap(
                            &format!("{} {unit}   Ctrl+O to {hint}", steps.len()),
                            cols,
                        ));
                    }
                    for step in steps {
                        let state = match step.outcome {
                            Some(Outcome::Done) if *folded && !expanded => continue,
                            Some(Outcome::Done) => "done",
                            Some(Outcome::Blocked) => "blocked",
                            Some(Outcome::Failed) => "failed",
                            Some(Outcome::Unknown) => "unknown",
                            Some(Outcome::Cut) => "cut",
                            None if *folded => "unfinished",
                            None => "running",
                        };
                        rows.extend(wrap(
                            &format!("|  {}   {state}", printable(&step.tool)),
                            cols,
                        ));
                    }
                    rows
                }
                Content::Stream { .. } => unreachable!(),
            };
        }
        &self.rows
    }
}

#[derive(Default)]
pub struct Transcript {
    blocks: Vec<(Content, Block)>,
    expanded: bool,
    pub scroll: usize,
    /// Rows below the last view, before anything new arrived.
    shown: usize,
}

impl Transcript {
    fn push(&mut self, content: Content) {
        self.blocks.push((content, Block::default()));
    }

    pub fn prepend(&mut self, mut history: Self) {
        history.blocks.append(&mut self.blocks);
        self.blocks = history.blocks;
    }

    pub fn empty(&self) -> bool {
        self.blocks.is_empty()
    }

    pub fn message(&mut self, role: Role, text: String) {
        self.push(Content::Message(role, text));
    }

    pub fn notice(&mut self, text: impl Into<String>) {
        self.push(Content::Notice(text.into()));
    }

    pub fn chunk(&mut self, run: &str, text: &str) {
        let piece = printable(text);
        for (content, _) in self.blocks.iter_mut().rev() {
            if let Content::Stream {
                run: current,
                pending,
                ..
            } = content
                && current == run
            {
                pending.push_str(&piece);
                return;
            }
        }
        self.push(Content::Stream {
            run: run.into(),
            text: String::new(),
            pending: piece,
        });
    }

    pub fn tool(&mut self, run: &str, call: &str, tool: &str, outcome: Option<Outcome>) {
        for (content, block) in self.blocks.iter_mut().rev() {
            if let Content::Work {
                run: current,
                steps,
                folded: false,
            } = content
                && current == run
            {
                if let Some(step) = steps
                    .iter_mut()
                    .find(|s| s.call == call && s.outcome.is_none())
                {
                    step.outcome = outcome;
                } else {
                    steps.push(Step {
                        call: call.into(),
                        tool: tool.into(),
                        outcome,
                    });
                }
                block.width = None;
                return;
            }
        }
        self.push(Content::Work {
            run: run.into(),
            steps: vec![Step {
                call: call.into(),
                tool: tool.into(),
                outcome,
            }],
            folded: false,
        });
    }

    pub fn finish(&mut self, run: &str, answer: Option<String>) {
        let mut streamed = Block::default();
        self.blocks.retain_mut(|(content, block)| {
            match content {
                Content::Stream { run: current, .. } if current == run => {
                    if answer.is_some() {
                        streamed.rows = std::mem::take(&mut block.rows);
                    }
                    return answer.is_none();
                }
                Content::Work {
                    run: current,
                    folded,
                    ..
                } if current == run => {
                    *folded = true;
                    block.width = None;
                }
                _ => (),
            }
            true
        });
        if let Some(text) = answer {
            // Remember the height of the text this replaces to hold a scrolled view.
            self.blocks
                .push((Content::Message(Role::Assistant, text), streamed));
        }
    }

    pub fn toggle(&mut self) {
        self.expanded = !self.expanded;
        for (content, block) in &mut self.blocks {
            if matches!(content, Content::Work { .. }) {
                block.width = None;
            }
        }
    }

    /// Text that arrives below a scrolled view must not move what is being read.
    fn hold_place(&mut self, cols: usize) {
        let mut below = self.shown;
        for (content, block) in self.blocks.iter_mut().rev() {
            let old = block.rows.len();
            if below == 0 && old == 0 {
                break; // Older text that was never shown, not new text.
            }
            let resized = block.width.is_some_and(|width| width != cols);
            let new = block.render(content, cols, self.expanded).len();
            let (was, now) = if below < old && resized {
                (below, below * new / old)
            } else {
                (old, new)
            };
            self.scroll = self.scroll.saturating_add(now).saturating_sub(was);
            if below < old {
                break;
            }
            below -= old;
        }
    }

    pub fn view(&mut self, cols: usize, height: usize) -> Vec<String> {
        if self.scroll > 0 && self.shown > 0 {
            self.hold_place(cols);
        }
        self.shown = self.scroll;
        let mut visible = Vec::new();
        let mut skip = self.scroll;
        for (content, block) in self.blocks.iter_mut().rev() {
            let rows = block.render(content, cols, self.expanded);
            let end = rows.len().saturating_sub(skip);
            skip = skip.saturating_sub(rows.len());
            visible.extend(
                rows[..end]
                    .iter()
                    .rev()
                    .take(height - visible.len())
                    .cloned(),
            );
            if visible.len() == height {
                break;
            }
        }
        if self.scroll > 0 && visible.len() < height {
            self.scroll = self.scroll.saturating_sub(skip + height - visible.len());
            self.shown = self.scroll;
            return self.view(cols, height);
        }
        visible.reverse();
        visible
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_and_blocked_steps_remain_after_folding() {
        let mut log = Transcript::default();
        log.tool("r", "1", "read", None);
        log.tool("r", "2", "write", Some(Outcome::Blocked));
        log.tool("r", "1", "read", Some(Outcome::Done));
        log.tool("r", "3", "exec", Some(Outcome::Failed));
        log.finish("r", Some("answer".into()));
        let view = log.view(90, 12).join(" ");
        assert!(view.contains("write") && view.contains("exec"));
        assert!(!view.contains("read"));
        log.toggle();
        assert!(log.view(90, 12).join(" ").contains("read"));
    }

    #[test]
    fn stream_is_joined_and_replaced_by_the_authoritative_answer() {
        let mut log = Transcript::default();
        log.chunk("r", "one");
        assert_eq!(log.view(20, 1), ["one"]);
        log.chunk("r", "two\nthree");
        assert_eq!(log.view(20, 2), ["onetwo", "three"]);
        log.finish("r", Some("corrected".into()));
        let text = log.view(20, 5).join(" ");
        assert!(text.contains("corrected") && !text.contains("onetwo"));
    }

    #[test]
    fn scrolled_text_stays_put_while_an_answer_grows_and_finishes() {
        let lines =
            |n: std::ops::Range<usize>| n.map(|n| format!("line {n}\n\n")).collect::<String>();
        let mut log = Transcript::default();
        log.message(Role::User, "question".into());
        log.chunk("r", &lines(0..20));
        log.view(40, 6);
        log.scroll = 10;
        let reading = log.view(40, 6);
        log.chunk("r", &lines(20..30));
        assert_eq!(log.view(40, 6), reading);
        log.tool("r", "1", "read", Some(Outcome::Done));
        log.notice("Retry");
        assert_eq!(log.view(40, 6), reading);
        log.toggle();
        assert_eq!(log.view(40, 6), reading);
        let whole = lines(0..30);
        log.finish("r", Some(whole.trim_end().into()));
        assert!(log.view(40, 6).contains(&"line 14".to_owned()));
        log.scroll = 0;
        assert_eq!(log.view(40, 6).last().unwrap(), "line 29");
        log.notice("Newest");
        assert_eq!(log.view(40, 6).last().unwrap(), "Newest");
    }

    #[test]
    fn a_resize_keeps_the_place_in_older_text() {
        let mut log = Transcript::default();
        log.notice("target");
        for _ in 0..20 {
            log.notice("a sentence that wraps into more rows ".repeat(4));
        }
        log.view(159, 5);
        log.scroll = usize::MAX;
        assert_eq!(log.view(159, 5)[0], "target");
        log.scroll -= 2;
        let below = log.view(159, 5);
        for cols in [80, 40, 106, 159] {
            log.view(cols, 5);
        }
        assert_eq!(log.view(159, 5), below);
    }
}
