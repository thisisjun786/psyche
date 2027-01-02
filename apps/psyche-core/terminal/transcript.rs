// SPDX-License-Identifier: AGPL-3.0-only
//! Only visible messages, public tool outcomes and local status belong here.
use crate::{
    answer,
    editor::{printable, width},
    markdown,
    selection::{self, Place, Selection},
    style::{Ink, Line, keys},
};
use psys::protocol::{Outcome, Role};
use std::sync::atomic::{AtomicU64, Ordering};

struct Step {
    call: String,
    tool: String,
    outcome: Option<Outcome>,
}

impl Step {
    fn row(&self, running: bool) -> Line {
        let tool = printable(&self.tool);
        let failed = |state| Line::new(Ink::Failed, format!("\u{2715} {tool}   {state}"));
        match self.outcome {
            None if running => Line::new(Ink::Accent, "\u{25c9} ")
                .with(Ink::Mark, tool)
                .with(Ink::Accent, "   running"),
            None => Line::new(Ink::Muted, tool + "   unfinished"),
            Some(Outcome::Done) => {
                let looks = matches!(&*tool, "read" | "ls" | "find" | "grep");
                let ink = if looks { Ink::Muted } else { Ink::Text };
                Line::new(ink, tool).with(Ink::Muted, "   done")
            }
            Some(Outcome::Blocked) => failed("blocked"),
            Some(Outcome::Failed) => failed("failed"),
            Some(Outcome::Unknown) => Line::new(Ink::Waiting, format!("! {tool}   unknown")),
            Some(Outcome::Cut) => Line::new(Ink::Muted, tool + "   cut"),
        }
    }
}

/// Steps stay out of the conversation until somebody asks for them. Only one that
/// may have happened without a confirmation is worth a look by itself.
fn work(steps: &[Step], folded: bool, expanded: bool, cols: usize) -> Vec<Line> {
    let mut rows = Vec::new();
    if folded && expanded {
        let unit = if steps.len() == 1 { "step" } else { "steps" };
        let mut line = Line::new(Ink::Muted, format!("\u{25e6} {} {unit}   ", steps.len()));
        line.append(&keys(&[("ctrl+o", "fold")], usize::MAX));
        rows.extend(line.wrap(cols));
    }
    let shown = |step: &&Step| expanded || step.outcome == Some(Outcome::Unknown);
    for (n, step) in steps.iter().filter(shown).enumerate() {
        let mut rail = if n == 0 { "\u{256d} " } else { "\u{251c} " };
        for part in step.row(!folded).wrap(cols.saturating_sub(width(rail))) {
            rows.push(Line::after(Line::new(Ink::Muted, rail), &part));
            rail = "\u{2502} ";
        }
    }
    rows
}

/// One line of a reference the person asked for.
#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    Title(String),
    Pair(String, String),
    Text(String),
}

fn sheet(entries: &[Entry], cols: usize) -> Vec<Line> {
    const INDENT: usize = 2;
    let keys = entries.iter().filter_map(|entry| match entry {
        Entry::Pair(key, _) => Some(width(&printable(key))),
        _ => None,
    });
    let column = keys.max().unwrap_or(0) + INDENT;
    // With no room beside the names, each explanation goes below its name.
    let beside = cols >= INDENT + column + 24;
    let mut rows = Vec::new();
    for entry in entries {
        match entry {
            Entry::Title(text) => {
                rows.push(Line::default());
                rows.extend(Line::new(Ink::Mark, printable(text)).wrap(cols));
            }
            Entry::Text(text) => rows.extend(Line::new(Ink::Muted, printable(text)).wrap(cols)),
            Entry::Pair(key, about) => {
                let key = Line::new(Ink::Accent, printable(key).replace('\n', " "));
                let indent = if beside { INDENT + column } else { INDENT * 2 };
                let about = Line::new(Ink::Text, printable(about).replace('\n', " "));
                let mut about = about.wrap(cols.saturating_sub(indent)).into_iter();
                let mut names = key.wrap(cols.saturating_sub(INDENT)).into_iter();
                if beside {
                    let mut line = Line::new(Ink::Text, " ".repeat(INDENT));
                    line.append(&names.next().unwrap_or_default());
                    line.push(Ink::Text, &" ".repeat(indent - line.width()));
                    let about = about.next().unwrap_or_default();
                    line.append(&about);
                    line.soft = about.soft;
                    rows.push(line);
                }
                for (indent, line) in names
                    .map(|line| (INDENT, line))
                    .chain(about.map(|line| (indent, line)))
                {
                    let margin = Line::new(Ink::Text, " ".repeat(indent));
                    rows.push(Line::after(margin, &line));
                }
            }
        }
    }
    rows
}

/// How far a message sent during a run has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Steer {
    /// The current step still has to stop.
    Pending,
    Read,
    /// The run ended first.
    Unsent,
}

fn steer(text: &str, state: Steer, cols: usize) -> Vec<Line> {
    let state = match state {
        Steer::Pending => "   steering\u{2026}",
        Steer::Read => "",
        Steer::Unsent => "   not sent, the work ended first",
    };
    let line = Line::new(Ink::Accent, "steer  ")
        .with(Ink::Mark, printable(text))
        .with(Ink::Muted, state);
    banded(line.wrap(cols), "\u{21aa} ")
}

/// Below an answer that never reached its end.
const UNFINISHED: &str = "[interrupted]";

/// A quiet note about the work, a mark before its first row.
fn note(text: &str, cols: usize) -> Vec<Line> {
    let room = cols.saturating_sub(2).max(1);
    // Paths are common here, so break the rows at spaces.
    let rows = answer::render(text, room.max(width(text)));
    let rows = rows.iter().flat_map(|row| row.wrap_words(room));
    let rows = rows.enumerate().map(|(n, row)| {
        let mark = if n == 0 { "\u{203a} " } else { "  " };
        let mut text = Line::new(Ink::Muted, row.text().trim_end());
        text.soft = row.soft;
        Line::after(Line::new(Ink::Muted, mark), &text)
    });
    spaced(rows.collect())
}

/// Rows on the highlight band, with the mark of the speaker before the first.
fn banded(rows: Vec<Line>, mark: &str) -> Vec<Line> {
    let rows = rows.into_iter().enumerate().map(|(n, text)| {
        let mark = Line::new(Ink::Accent, if n == 0 { mark } else { "  " });
        let mut line = Line::after(mark, &text);
        line.tint = true;
        line
    });
    spaced(rows.collect())
}

enum Content {
    Sheet(Vec<Entry>),
    Message(Role, String),
    /// An answer that was still being written when its run ended.
    Unfinished(String),
    Notice(String),
    Failure(String),
    /// Words that redirect a run while it goes on.
    Steer {
        run: String,
        message: String,
        text: String,
        state: Steer,
    },
    /// Words that waited for their turn in a run.
    Queued {
        message: String,
        text: String,
    },
    /// What the model said beside its tools. It stays apart from the answer.
    Progress(String),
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

struct Block {
    /// Stays with the entry when its text takes another form.
    id: u64,
    rows: Vec<Line>,
    // None invalidates the cache on resize or when a step changes.
    width: Option<usize>,
}

impl Default for Block {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            rows: Vec::new(),
            width: None,
        }
    }
}

/// A blank row before a block keeps it apart from what came before.
fn spaced(mut rows: Vec<Line>) -> Vec<Line> {
    if !rows.is_empty() {
        rows.insert(0, Line::default());
    }
    rows
}

fn plain_rows(text: &str, cols: usize) -> Vec<Line> {
    Line::new(Ink::Text, text).wrap(cols)
}

impl Block {
    fn render(&mut self, content: &mut Content, cols: usize, expanded: bool) -> &[Line] {
        let fresh = self.width != Some(cols);
        self.width = Some(cols);
        if let Content::Stream { text, pending, .. } = content {
            if fresh {
                text.push_str(pending);
                self.rows = spaced(plain_rows(text, cols));
            } else if !pending.is_empty() {
                // Only the last line can still grow, even for a book-length answer.
                text.push_str(pending);
                let mut tail = self.rows.pop().unwrap_or_default();
                tail.push(Ink::Text, pending);
                self.rows.extend(plain_rows(tail.text(), cols));
            }
            pending.clear();
        } else if fresh {
            self.rows = match content {
                Content::Message(Role::Assistant, text) => spaced(answer::render(text, cols)),
                Content::Unfinished(text) => {
                    let mut rows = spaced(answer::render(text, cols));
                    rows.push(Line::new(Ink::Waiting, UNFINISHED).clip(cols));
                    rows
                }
                Content::Message(Role::User, text) | Content::Queued { text, .. } => {
                    banded(Line::new(Ink::Mark, printable(text)).wrap(cols), "( ")
                }
                Content::Steer { text, state, .. } => steer(text, *state, cols),
                Content::Progress(text) => note(text, cols),
                Content::Notice(text) => Line::new(Ink::Muted, printable(text)).wrap(cols),
                Content::Sheet(entries) => sheet(entries, cols),
                Content::Failure(cause) => {
                    let text = format!("\u{2715} Error: {}", printable(cause));
                    Line::new(Ink::Failed, text).wrap(cols)
                }
                Content::Work { steps, folded, .. } => spaced(work(steps, *folded, expanded, cols)),
                Content::Stream { .. } => unreachable!(),
            };
        }
        &self.rows
    }
}

/// The code blocks of a parsed answer, in order.
fn code(node: markdown::Node, found: &mut Vec<String>) {
    if let markdown::Kind::Code { text, .. } = node.kind {
        found.push(text);
    }
    for child in node.children {
        code(child, found);
    }
}

#[derive(Default)]
pub struct Transcript {
    blocks: Vec<(Content, Block)>,
    expanded: bool,
    pub scroll: usize,
    /// Messages that came while the end was out of sight.
    pub unseen: usize,
    /// The entry and the row of it on each row of the last view.
    seen: Vec<(u64, usize)>,
    /// The columns of the last view.
    cols: usize,
    selection: Option<Selection>,
    /// Rows below the last view, before anything new arrived.
    shown: usize,
    /// Show the last block from its first row in the next view.
    from_top: bool,
}

impl Transcript {
    fn push(&mut self, content: Content) {
        let message = matches!(
            content,
            Content::Message(..)
                | Content::Progress(_)
                | Content::Stream { .. }
                | Content::Queued { .. }
                | Content::Failure(_)
        );
        self.unseen += usize::from(message && self.scroll > 0);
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

    pub fn queued(&mut self, message: String, text: String) {
        self.push(Content::Queued { message, text });
    }

    /// Show an answer where it belongs, above the message that followed it.
    pub fn answered(&mut self, before: &str, text: String) {
        let at = self.blocks.iter().position(|(content, _)| {
            matches!(content, Content::Steer { message, .. } | Content::Queued { message, .. }
                if message == before)
        });
        let answer = (Content::Message(Role::Assistant, text), Block::default());
        let Some(at) = at else {
            self.blocks.push(answer);
            return;
        };
        // The recorded answer replaces what was streamed since the last message.
        for before in (0..at).rev() {
            match self.blocks[before].0 {
                Content::Message(Role::Assistant, _) | Content::Unfinished(_) => {
                    let id = self.blocks[before].1.id;
                    self.blocks[before] = answer;
                    self.blocks[before].1.id = id;
                    return;
                }
                Content::Message(..) | Content::Steer { .. } | Content::Queued { .. } => break,
                _ => (),
            }
        }
        self.blocks.insert(at, answer);
    }

    pub fn notice(&mut self, text: impl Into<String>) {
        self.push(Content::Notice(text.into()));
    }

    /// Add a reference. A long one opens at its top, not at its end.
    pub fn sheet(&mut self, entries: Vec<Entry>) {
        self.push(Content::Sheet(entries));
        self.scroll = 0;
        self.from_top = true;
    }

    pub fn failure(&mut self, cause: impl Into<String>) {
        self.push(Content::Failure(cause.into()));
    }

    /// Words that redirect the run. They wait until [`Self::settle`] says it reads them.
    pub fn steer(&mut self, run: &str, message: String, text: String) {
        self.push(Content::Steer {
            run: run.into(),
            message,
            text,
            state: Steer::Pending,
        });
    }

    /// The run reads a message now. What it says next belongs below that message,
    /// so everything it said before becomes a part of its own.
    pub fn settle(&mut self, run: &str, message: &str) {
        // Words that redirect it cut off what it was saying. Others waited for the
        // end of it. Should it have been whole, `answered` still puts that right.
        let cut = self.blocks.iter().any(
            |(content, _)| matches!(content, Content::Steer { message: held, .. } if held == message),
        );
        for (content, block) in &mut self.blocks {
            match content {
                Content::Steer {
                    message: held,
                    state,
                    ..
                } if held == message => {
                    *state = Steer::Read;
                    block.width = None;
                }
                Content::Work {
                    run: current,
                    folded,
                    ..
                } if current == run => {
                    *folded = true;
                    block.width = None;
                }
                Content::Stream {
                    run: current,
                    text,
                    pending,
                } if current == run => {
                    text.push_str(pending);
                    let text = std::mem::take(text);
                    *content = if cut && !text.trim().is_empty() {
                        Content::Unfinished(text)
                    } else {
                        Content::Message(Role::Assistant, text)
                    };
                    block.width = None;
                }
                _ => (),
            }
        }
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

    /// The model is asked again, so what it said of this answer is void.
    pub fn restart(&mut self, run: &str) {
        for (content, block) in &mut self.blocks {
            if let Content::Stream {
                run: current,
                text,
                pending,
            } = content
                && current == run
            {
                text.clear();
                pending.clear();
                block.width = None;
            }
        }
    }

    /// A note replaces what was streamed of it. The steps that follow belong
    /// below it, unless an earlier one still runs.
    pub fn progress(&mut self, run: &str, text: &str) {
        for (content, block) in &mut self.blocks {
            if let Content::Work {
                run: current,
                steps,
                folded: folded @ false,
            } = content
                && current == run
                && steps.iter().all(|step| step.outcome.is_some())
            {
                *folded = true;
                block.width = None;
            }
        }
        let note = Content::Progress(text.into());
        let streamed = self.blocks.iter_mut().rev().find(
            |(content, _)| matches!(content, Content::Stream { run: current, .. } if current == run),
        );
        match streamed {
            Some((content, block)) => {
                *content = note;
                block.width = None;
            }
            None => self.push(note),
        }
    }

    pub fn tool(&mut self, run: &str, call: &str, tool: &str, outcome: Option<Outcome>) {
        // A worker outlives the words that redirect the run it belongs to.
        for (content, block) in self.blocks.iter_mut().rev() {
            if let Content::Work {
                run: current,
                steps,
                folded: true,
            } = content
                && current == run
                && let Some(step) = steps
                    .iter_mut()
                    .find(|s| s.call == call && s.outcome.is_none())
            {
                step.outcome = outcome;
                block.width = None;
                return;
            }
        }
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
        let mut below_stream = false;
        for (content, block) in &mut self.blocks {
            if let Content::Stream {
                run: current,
                text,
                pending,
            } = content
                && current == run
                && answer.is_none()
            {
                text.push_str(pending);
                *content = Content::Unfinished(std::mem::take(text));
                block.width = None;
            }
        }
        // Nothing was said after the last try, so nothing is unfinished.
        self.blocks.retain(
            |(content, _)| !matches!(content, Content::Unfinished(text) if text.trim().is_empty()),
        );
        self.blocks.retain_mut(|(content, block)| {
            // The answer lands below what came after its stream. Count those rows
            // as part of what it replaces, so a scrolled view follows the text.
            if below_stream {
                streamed.rows.append(&mut block.rows);
                block.width = None;
            }
            match content {
                Content::Stream { run: current, .. } if current == run => {
                    streamed.id = block.id;
                    streamed.rows.append(&mut block.rows);
                    below_stream = true;
                    return false;
                }
                Content::Work {
                    run: current,
                    folded,
                    ..
                } if current == run => {
                    *folded = true;
                    block.width = None;
                }
                Content::Steer {
                    run: current,
                    state: state @ Steer::Pending,
                    ..
                } if current == run => {
                    *state = Steer::Unsent;
                    block.width = None;
                }
                _ => (),
            }
            true
        });
        if let Some(text) = answer {
            self.unseen += usize::from(!below_stream && self.scroll > 0);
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
            // Hidden steps have no rows either way.
            if below == 0 && old == 0 && !matches!(content, Content::Work { .. }) {
                break; // Older text that was never shown, not new text.
            }
            let resized = block.width.is_some_and(|width| width != cols);
            // Another form of the same text has other rows, so find the words again.
            let before = (below < old && block.width.is_none()).then(|| block.rows.clone());
            let new = block.render(content, cols, self.expanded).len();
            let (was, now) = if let Some(before) = before {
                let edge = selection::same_row(&before, &block.rows, old - below);
                (below, new - edge)
            } else if below < old && resized {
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

    /// The last rows, laid out in `cols`. A tinted row brings its own margin of two
    /// cells, so its band can start at the edge.
    pub fn view(&mut self, cols: usize, height: usize) -> Vec<Line> {
        if self.scroll > 0 && self.shown > 0 {
            self.hold_place(cols);
        }
        if std::mem::take(&mut self.from_top)
            && let Some((content, block)) = self.blocks.last_mut()
        {
            let rows = block.render(content, cols, self.expanded).len();
            self.scroll = rows.saturating_sub(height);
        }
        self.shown = self.scroll;
        self.cols = cols;
        self.seen.clear();
        let mut visible = Vec::new();
        let mut skip = self.scroll;
        for (content, block) in self.blocks.iter_mut().rev() {
            let id = block.id;
            let rows = block.render(content, cols, self.expanded);
            let end = rows.len().saturating_sub(skip);
            skip = skip.saturating_sub(rows.len());
            let from = end.saturating_sub(height - visible.len());
            visible.extend(rows[from..end].iter().rev().cloned());
            self.seen.extend((from..end).rev().map(|row| (id, row)));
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
        self.seen.reverse();
        if self.scroll == 0 {
            self.unseen = 0;
        }
        self.mark(&mut visible);
        visible
    }

    /// The laid out entries that a selection can reach into.
    fn entries(&self) -> Vec<selection::Entry<'_>> {
        let blocks = self.blocks.iter();
        blocks.map(|(_, b)| (b.id, b.rows.as_slice())).collect()
    }

    /// Show what is selected in the rows of this view.
    fn mark(&mut self, visible: &mut [Line]) {
        let Some(mut selection) = self.selection.take() else {
            return;
        };
        let entries = self.entries();
        if !selection.settle(&entries) {
            return;
        }
        for (id, part) in selection.parts(&entries) {
            let rows = entries.iter().find(|(own, _)| *own == id);
            let rows = rows.map_or(&[][..], |(_, rows)| rows);
            // The rows of an entry stand together.
            let Some(top) = self.seen.iter().position(|(own, _)| *own == id) else {
                continue;
            };
            let mut start = selection::start(rows, self.seen[top].1);
            for (line, _) in visible[top..]
                .iter_mut()
                .zip(&self.seen[top..])
                .take_while(|(_, (own, _))| *own == id)
            {
                let end = start + line.words().len();
                let (from, to) = (part.start.max(start), part.end.min(end));
                let next = end + line.soft.unwrap_or(1);
                if from < to {
                    *line = line.select(from - start..to - start);
                }
                start = next;
            }
        }
        self.selection = Some(selection);
    }

    /// What stands in a cell of the last view. A tinted row starts at its edge, and
    /// any other one after `margin` cells.
    fn place(&self, row: usize, column: usize, margin: usize) -> Option<Place> {
        let (id, at) = *self.seen.get(row).or(self.seen.last())?;
        let (_, block) = self.blocks.iter().find(|(_, block)| block.id == id)?;
        let margin = if block.rows.get(at)?.tint { 0 } else { margin };
        // Below the last row is the end of it.
        let below = row >= self.seen.len();
        let x = if below {
            usize::MAX
        } else {
            column.saturating_sub(margin)
        };
        Some(Place::hit(id, &block.rows, at, x))
    }

    /// Start over at this cell. Nothing is selected until the pointer moves.
    pub fn press(&mut self, row: usize, column: usize, margin: usize) {
        self.selection = self.place(row, column, margin).map(Selection::at);
    }

    /// Select from where the button was pressed through this cell.
    pub fn stretch(&mut self, row: usize, column: usize, margin: usize) {
        let Some(head) = self.place(row, column, margin) else {
            return;
        };
        if let Some(mut selection) = self.selection.take() {
            selection.extend(head, &self.entries());
            self.selection = Some(selection);
        }
    }

    pub fn selecting(&self) -> bool {
        self.selection.as_ref().is_some_and(Selection::is_open)
    }

    pub fn deselect(&mut self) {
        self.selection = None;
    }

    /// The selected text as it was written, without the breaks of the layout.
    pub fn selected(&mut self) -> Option<String> {
        let (a, b) = self.selection.as_ref()?.ends()?;
        let index = |id| self.blocks.iter().position(|(_, block)| block.id == id);
        let (a, b) = (index(a)?, index(b)?);
        // An entry out of sight may have changed since it was last laid out.
        for (content, block) in &mut self.blocks[a.min(b)..=a.max(b)] {
            if block.width.is_none() {
                block.render(content, self.cols, self.expanded);
            }
        }
        let entries = self.entries();
        let text = self.selection.as_ref()?.text(&entries);
        let text = text.trim_matches('\n');
        (!text.is_empty()).then(|| text.to_owned())
    }

    /// The answers as the model wrote them, the last one first.
    fn answers(&self) -> impl Iterator<Item = &str> {
        let blocks = self.blocks.iter().rev();
        blocks.filter_map(|(content, _)| match content {
            Content::Message(Role::Assistant, text) | Content::Unfinished(text) => {
                Some(text.as_str())
            }
            _ => None,
        })
    }

    pub fn last_answer(&self) -> Option<&str> {
        self.answers().next()
    }

    /// The last block of code, from the last answer that has one.
    pub fn last_code(&self) -> Option<String> {
        self.answers().find_map(|text| {
            let mut found = Vec::new();
            code(markdown::parse(text)?, &mut found);
            let text = found.pop()?;
            Some(text.strip_suffix('\n').unwrap_or(&text).to_owned())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::plain;

    #[test]
    fn steps_stay_hidden_until_asked_for_unless_their_outcome_is_unknown() {
        let mut log = Transcript::default();
        log.tool("r", "1", "read", None);
        log.tool("r", "2", "write", Some(Outcome::Blocked));
        log.tool("r", "1", "read", Some(Outcome::Done));
        log.tool("r", "3", "shell", Some(Outcome::Failed));
        assert!(log.view(90, 12).is_empty());
        log.finish("r", Some("answer".into()));
        assert_eq!(plain(&log.view(90, 12)), ["", "answer"]);
        log.toggle();
        let view = plain(&log.view(90, 12)).join(" ");
        for tool in [
            "read   done",
            "write   blocked",
            "shell   failed",
            "3 steps",
        ] {
            assert!(view.contains(tool), "{view}");
        }
        log.toggle();
        assert_eq!(plain(&log.view(90, 12)), ["", "answer"]);
        log.tool("s", "4", "send", Some(Outcome::Unknown));
        log.finish("s", None);
        let view = plain(&log.view(90, 12)).join(" ");
        assert!(view.contains("send   unknown"), "{view}");
        assert!(!view.contains("shell"));
    }

    #[test]
    fn notes_stand_apart_from_the_answer_and_above_their_steps() {
        let mut log = Transcript::default();
        // A core that streams shows the words once, as the note they became.
        log.chunk("r", "Reading the ren");
        log.progress("r", "Reading the `renderer` first.");
        log.tool("r", "1", "read", None);
        log.tool("r", "1", "read", Some(Outcome::Done));
        log.progress("r", "Now the tests in `src/renderer_test.js`.");
        log.tool("r", "2", "shell", None);
        let notes = [
            "",
            "\u{203a} Reading the renderer first.",
            "",
            "\u{203a} Now the tests in",
            "  src/renderer_test.js.",
        ];
        assert_eq!(plain(&log.view(30, 9)), notes);
        for row in log.view(30, 9).iter().filter(|row| !row.is_empty()) {
            assert_eq!(*row, Line::new(Ink::Muted, row.text()));
        }
        log.tool("r", "2", "shell", Some(Outcome::Done));
        log.finish("r", Some("All tests pass.".into()));
        let done = [&notes[..], &["", "All tests pass."]].concat();
        assert_eq!(plain(&log.view(30, 9)), done);
        log.toggle();
        let rows = plain(&log.view(60, 20));
        let at = |text: &str| rows.iter().position(|row| row.contains(text)).unwrap();
        assert!(at("renderer") < at("read   done") && at("read   done") < at("Now the tests"));
        assert!(at("Now the tests") < at("shell   done") && at("shell   done") < at("All tests"));
    }

    #[test]
    fn a_steer_waits_then_settles_above_what_the_run_says_next() {
        let mut log = Transcript::default();
        log.chunk("r", "First plan.");
        log.tool("r", "w", "delegate", None);
        log.steer("r", "7".into(), "Skip the tests".into());
        // The cut answer can still deliver a last piece.
        log.chunk("r", " More.");
        assert_eq!(
            plain(&log.view(60, 9)),
            [
                "",
                "First plan. More.",
                "",
                "\u{21aa} steer  Skip the tests   steering\u{2026}",
            ]
        );
        log.settle("r", "7");
        log.chunk("r", "New plan.");
        // The worker started before the words and returns after them.
        log.tool("r", "w", "delegate", Some(Outcome::Done));
        log.finish("r", Some("New plan. Done.".into()));
        let settled = [
            "",
            "First plan. More.",
            "[interrupted]",
            "",
            "\u{21aa} steer  Skip the tests",
            "",
            "New plan. Done.",
        ];
        assert_eq!(plain(&log.view(60, 10)), settled);
        log.toggle();
        let steps = plain(&log.view(60, 20)).join("\n");
        assert_eq!(steps.matches("delegate").count(), 1, "{steps}");
        assert!(steps.contains("delegate   done"));
    }

    #[test]
    fn an_earlier_answer_lands_above_the_message_that_followed_it() {
        let mut log = Transcript::default();
        log.message(Role::User, "First".into());
        log.queued("7".into(), "Then this".into());
        log.answered("7", "Streamed".into());
        log.answered("7", "One".into());
        log.finish("1", Some("Two".into()));
        let rows = log.view(40, 20);
        let rows: Vec<_> = rows.iter().map(|l| l.text().trim()).collect();
        let words: Vec<_> = rows.into_iter().filter(|r| !r.is_empty()).collect();
        assert_eq!(words, ["( First", "One", "( Then this", "Two"]);
    }

    #[test]
    fn a_steer_the_run_never_read_says_so() {
        let mut log = Transcript::default();
        log.steer("r", "7".into(), "Too late".into());
        log.finish("other", None);
        assert!(log.view(60, 9)[1].text().contains("steering"));
        log.finish("r", None);
        assert!(log.view(60, 9)[1].text().contains("not sent"));
    }

    #[test]
    fn stream_is_joined_and_replaced_by_the_authoritative_answer() {
        let mut log = Transcript::default();
        log.chunk("r", "one");
        assert_eq!(log.view(20, 1), ["one"]);
        log.chunk("r", "two\nthree");
        assert_eq!(log.view(20, 2), ["onetwo", "three"]);
        log.finish("r", Some("corrected".into()));
        let text = plain(&log.view(20, 5)).join(" ");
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
        assert_eq!(log.view(40, 6), reading);
        log.scroll = 0;
        assert_eq!(*log.view(40, 6).last().unwrap(), "line 29");
        log.notice("Newest");
        assert_eq!(*log.view(40, 6).last().unwrap(), "Newest");
    }

    #[test]
    fn scrolled_text_stays_put_when_its_layout_drops_rows_above_it() {
        for start in [
            "start",
            &"<https://x.org/ab> [x.org/cd](x.org/cd) ".repeat(20),
        ] {
            let mut log = Transcript::default();
            let mut text = format!("{start}{}", "\n".repeat(60));
            for n in 0..30 {
                text += &format!("**line {n}**\n\n\n");
            }
            log.chunk("r", &text);
            log.view(40, 9);
            log.scroll = 20;
            let last = |view: Vec<Line>| {
                let rows = view.iter().rev().map(|row| row.text().replace('*', ""));
                rows.into_iter().find(|row| !row.is_empty()).unwrap()
            };
            let reading = last(log.view(40, 9));
            log.finish("r", Some(text));
            assert_eq!(last(log.view(40, 9)), reading);
        }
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
