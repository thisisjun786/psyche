// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    accounts::{self, Step},
    activity::pulse,
    clipboard::Copied,
    commands::{self, Choices, Known},
    editor::{Draft, Editor, printable},
    files::Files,
    keys::{Edit, Step as Way},
    menu::Menu,
    panel,
    picker::{Act, Kind, Picker, Source},
    session::{Next, Reply, Session},
    sessions::{self, Recent},
    style::{Ink, Line, Theme, keys},
    transcript::Entry,
};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind},
    queue,
    terminal::{Clear, ClearType},
};
use psys::protocol::{Request, When};
use psys_model::Provider;
use std::collections::VecDeque;
use std::io::{self, Write};
use std::ops::Range;
use std::time::Duration;

/// From this width the board stands beside the conversation.
const WIDE: usize = 140;
/// Columns of the board and its divider. The conversation has all the others.
const DEFAULT_SIDEBAR: usize = 38;
/// The board stays readable at this width, and the conversation at that one.
const MIN_SIDEBAR: usize = 26;
const MIN_CONVERSATION: usize = 60;
/// Rows that one notch of the mouse wheel moves.
const NOTCH: usize = 3;
/// How often a selection that is held at an edge scrolls by one row.
const CREEP: Duration = Duration::from_millis(40);
/// How long the status line says what became of a copy.
const SAID: Duration = Duration::from_secs(4);
/// Waiting messages shown above the composer.
const TRAY: usize = 3;
/// Items of the model's list shown above the composer.
const PARTS: usize = 6;
const LARGE: &[&str] = &[
    "⠀⠀⢀⣤⣶⣾⣿⣿⠿⠷⠶⢄⡀⠀⠀⠀⠀⢀⡠⠶⠾⠿⣿⣿⣷⣶⣤⡀⠀⠀",
    "⠀⣴⣿⣿⡿⠛⠉⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠉⠛⢿⣿⣿⣦⠀",
    "⣸⣿⣿⠏⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠹⣿⣿⣇",
    "⣿⣿⡏⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⢹⣿⣿",
    "⢻⣿⡇⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⢸⣿⡟",
    "⠈⢿⣇⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⣸⡿⠁",
    "⠀⠀⠙⢦⠀⠀⠀⢀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⡀⠀⠀⠀⡴⠋⠀⠀",
    "⠀⠀⠀⠀⠀⠀⣴⠏⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠹⣦⠀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⢐⣿⡀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⢀⣿⡂⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠈⢿⣷⡀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⢀⣾⡿⠁⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠈⠻⢿⣷⣦⣤⡤⠂⠀⠀⠐⢤⣤⣴⣾⡿⠟⠁⠀⠀⠀⠀⠀⠀",
];
const SMALL: &[&str] = &[
    "⢀⣴⣾⠟⠛⠓⠂⠀⠀⠐⠚⠛⠻⣷⣦⡀",
    "⣾⡟⠁⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠈⢻⣷",
    "⢿⡇⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⢸⡿",
    "⠈⠳⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠞⠁",
    "⠀⠀⠀⣾⠀⠀⠀⠀⠀⠀⠀⠀⣷⠀⠀⠀",
    "⠀⠀⠀⠹⢦⣄⡀⠀⠀⢀⣠⡴⠏⠀⠀⠀",
];
const TITLE: &str = "P   S   Y   C   H   E";
/// The cells left free on each side of the conversation and the status.
const MARGIN: usize = 2;
/// Rows below a centered composer that are enough for the menu.
const MENU_BELOW: usize = 6;

#[derive(Default)]
pub struct Screen {
    pub session: Session,
    pub editor: Editor,
    pub files: Files,
    pub folder: String,
    pub recent: Vec<Recent>,
    pub in_files: bool,
    /// Show what the background engines do.
    pub debug: bool,
    /// The width the person gave the board. A smaller window only narrows it.
    pub sidebar: Option<usize>,
    /// The divider is held with the mouse.
    pub dragging: bool,
    /// Rows of the board above its first visible one.
    pub board_scroll: usize,
    pub regions: Regions,
    pub menu: Menu,
    /// The open sheet. It has the keys until Enter or Esc.
    pub picker: Option<Picker>,
    /// Work for the core's offline commands, taken by the main loop.
    pub job: Option<Job>,
    /// A line that looked like a mistyped command. Enter again sends it.
    pub unsure: Option<String>,
    /// The sheet of skills opened inside a message, which goes with the skill.
    pub with_message: bool,
    /// The text that stood here when someone asked to leave. The next one leaves.
    pub leaving: Option<String>,
    /// A `/resume` line that waits for a fresh list, because another window may
    /// have started the conversation since.
    pub lookup: Option<String>,
    /// Lines entered while the conversation was still opening, oldest first.
    pub held: VecDeque<Draft>,
    /// The button is down over the conversation, and the pointer is here now.
    pub grip: Option<Grip>,
    /// Text on its way to the clipboard, taken by the main loop.
    pub copies: Option<String>,
    /// A short word about what was just done, and when it leaves.
    pub said: Option<(Line, Duration)>,
}

pub struct Grip {
    column: usize,
    row: usize,
    /// When an edge last scrolled the conversation.
    crept: Duration,
    /// Other rows stand under the pointer since it last moved.
    moved: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Job {
    /// Refresh the list for the menu, and print it if asked to.
    Sessions {
        print: bool,
    },
    Cache,
    /// Show the sign-ins and the stored keys.
    /// With the provider that answers the conversation.
    Accounts {
        active: Option<String>,
    },
    /// Sign out, or choose which account comes first, with the core's own words.
    Account(Vec<String>),
    Login {
        provider: Provider,
        account: Option<String>,
    },
}

pub enum Finished {
    Sessions(Result<Vec<Recent>, String>, bool),
    Sheet(Result<Vec<Entry>, String>),
    Said(Result<String, String>),
    Copied(Copied),
}

/// Where the last frame put what the wheel can move.
#[derive(Clone, Default)]
pub struct Regions {
    /// The conversation: this many rows from the top, this many columns wide.
    rows: usize,
    split: usize,
    cols: usize,
    /// The board has the columns after `split` in this many rows.
    board: usize,
    /// The row of the status and the columns of the effort in it.
    effort: (usize, Range<usize>),
    /// The row and the columns of the way back to the latest message.
    latest: Option<(usize, Range<usize>)>,
}

/// What became of a line.
enum Outcome {
    Sent(Request),
    /// Handled here. The composer is cleared.
    Done,
    /// Refused. The text stays for a correction.
    Kept,
}

impl From<Option<Request>> for Outcome {
    fn from(request: Option<Request>) -> Self {
        request.map_or(Self::Kept, Self::Sent)
    }
}

#[derive(Default, Debug, PartialEq)]
struct Row {
    left: Line,
    right: Line,
    x: usize,
}

#[derive(Default)]
pub struct Frame {
    rows: Vec<Row>,
    split: usize,
    cursor: Option<(usize, usize)>,
}

impl Frame {
    /// Replace the key hints under a question while its keys are held back.
    pub fn hold_keys(&mut self) {
        if self.rows.len() >= 4
            && self.split >= 38
            && let Some(row) = self.rows.last_mut()
        {
            let line = Line::new(Ink::Muted, "  Waiting for keys to be released...");
            row.left = line.band(row.left.width());
        }
    }

    pub fn draw(
        &self,
        previous: &Frame,
        theme: Option<&Theme>,
        out: &mut impl Write,
    ) -> io::Result<()> {
        let mut bytes = Vec::new();
        queue!(bytes, Hide)?;
        let redraw = self.split != previous.split || self.rows.len() != previous.rows.len();
        if redraw {
            queue!(bytes, Clear(ClearType::All))?;
        }
        for (y, row) in self.rows.iter().enumerate() {
            if !redraw && previous.rows.get(y) == Some(row) {
                continue;
            }
            queue!(
                bytes,
                MoveTo(0, y as u16),
                Clear(ClearType::CurrentLine),
                MoveTo(row.x as u16, y as u16)
            )?;
            row.left.draw(theme, &mut bytes)?;
            if !row.right.is_empty() {
                queue!(bytes, MoveTo(self.split as u16, y as u16))?;
                row.right.draw(theme, &mut bytes)?;
            }
        }
        if let Some((x, y)) = self.cursor {
            queue!(bytes, MoveTo(x as u16, y as u16), Show)?;
        }
        out.write_all(&bytes)?;
        out.flush()
    }
}

impl Screen {
    fn opening(&self) -> bool {
        self.session.log.empty() && self.session.run.is_none() && self.held.is_empty()
    }

    /// Whether the board stands beside the conversation.
    fn wide(&self, cols: usize) -> bool {
        cols >= WIDE && !self.opening()
    }

    /// The columns the board takes from a window of `cols`.
    fn sidebar(&self, cols: usize) -> usize {
        let most = (cols / 2).min(cols.saturating_sub(MIN_CONVERSATION));
        let wanted = self.sidebar.unwrap_or(DEFAULT_SIDEBAR);
        wanted.clamp(MIN_SIDEBAR, most.max(MIN_SIDEBAR))
    }

    /// The model with its settings and use, each part after a dot. What matters
    /// least stands last.
    fn facts(&self) -> Vec<Line> {
        let s = &self.session;
        let muted = |text: String| Line::new(Ink::Muted, text);
        let mut facts = Vec::new();
        if let Some(model) = &s.model {
            let mut line = muted(format!("{model} {}", s.effort_now()));
            if let Some(next) = &s.next_effort {
                line.push(Ink::Accent, &format!(" \u{2192} {next} next"));
            }
            facts.push(line);
        }
        facts.extend(panel::context(&s.tally, s.window).map(muted));
        facts.extend(panel::cache(&s.tally).map(muted));
        facts.extend(panel::spent(&s.tally).map(muted));
        facts.extend(panel::cost(&s.tally).map(muted));
        let hint = s.effort_hint.as_ref().filter(|_| s.model.is_some());
        let hint = hint.filter(|hint| s.next_effort.as_ref() != Some(hint));
        facts.extend(hint.map(|effort| muted(format!("try /effort {effort}"))));
        facts
    }

    /// The last row, and the cells of the effort in it.
    fn status(&self, cols: usize) -> (Line, Range<usize>) {
        let s = &self.session;
        let agents = s.workers.iter().filter(|worker| worker.running()).count();
        let mut badges = Vec::new();
        if s.planning {
            badges.push(Line::new(Ink::Mark, "PLAN"));
        }
        if agents > 0 {
            badges.push(Line::new(Ink::Accent, format!("agents {agents}")));
        }
        // What the person can do now stands at the end.
        let hint = if let Some((said, _)) = &self.said {
            said.clone()
        } else if self.picker.is_some() && s.run.is_none() {
            keys(&[("esc", "close")], usize::MAX)
        } else if s.stopping.is_some() {
            Line::new(Ink::Waiting, "Stopping...")
        } else if s.waiting() {
            Line::new(Ink::Waiting, "Waiting...")
        } else if s.run.is_some() {
            keys(&[("ctrl+c", "stop")], usize::MAX)
        } else if self.leaving.as_deref() == Some(self.editor.text()) {
            Line::new(
                Ink::Waiting,
                if self.editor.text().is_empty() {
                    "Ctrl+C again leaves."
                } else {
                    "Unsent text. Ctrl+D again leaves."
                },
            )
        } else {
            keys(&[("/", "commands")], usize::MAX)
        };
        let join = |parts: &[Line]| Line::joined(parts, " \u{b7} ");
        let room = cols.saturating_sub(hint.width() + 4);
        let mut path = Line::new(Ink::Muted, &self.folder);
        if let Some(branch) = self.files.branch() {
            path.push(Ink::Muted, &format!(" ({branch})"));
        }
        // In a narrow window the numbers go first, then the path shrinks. A few
        // cells of a path say nothing.
        let mut facts = self.facts();
        let (info, before) = loop {
            let rest = join(&[&facts[..], &badges[..]].concat());
            if path.is_empty() && rest.width() <= room {
                break (rest, 0);
            }
            let least = path.width().min(if facts.is_empty() { 12 } else { 24 });
            let free = room.saturating_sub(rest.width() + if rest.is_empty() { 0 } else { 3 });
            if !path.is_empty() && free >= least {
                let path = path.clip(free);
                let before = path.width() + 3;
                break (join(&[path, rest]), before);
            }
            if facts.pop().is_none() {
                break (rest, 0);
            }
        };
        // The first fact is the model, and its settings follow the name.
        let model = self.session.model.as_deref().filter(|_| !facts.is_empty());
        let effort = model.map_or(0..0, |model| {
            let start = before + Line::new(Ink::Muted, model).clip(usize::MAX).width() + 1;
            start..(before + facts[0].clip(usize::MAX).width()).min(room)
        });
        let mut line = info.clip(room);
        if !line.is_empty() {
            line.push(Ink::Muted, "    ");
        }
        line.append(&hint);
        (line.clip(cols), effort)
    }

    /// Shown while the composer is empty.
    fn placeholder(&self) -> &'static str {
        if self.session.run.is_some() {
            "Enter to steer \u{b7} /follow to queue"
        } else if self.opening() {
            "What should we work on?"
        } else {
            "Send a message"
        }
    }

    /// One line about the work that goes on. It is gone once the answer is there.
    fn live(&self, cols: usize) -> Option<Line> {
        let s = &self.session;
        let work = s.work.as_ref()?;
        let agents = s.workers.iter().filter(|worker| worker.running()).count();
        let doing = match agents {
            0 => work.phrase(s.now),
            1 => "Working with 1 agent".into(),
            n => format!("Working with {n} agents"),
        };
        let time = format!(" \u{b7} {}", work.elapsed(s.now));
        let mut line = pulse(s.now);
        // What stays from before is quieter than what happens now.
        let (now, before) = doing.split_at(doing.find(" \u{b7} ").unwrap_or(doing.len()));
        line.push(Ink::Text, now);
        line.push(Ink::Muted, before);
        // A long command gives way to the time.
        let mut line = line.shorten(cols.saturating_sub(crate::editor::width(&time)));
        line.push(Ink::Muted, &time);
        if let Some((ink, detail)) = work.detail(s.now) {
            line.push(Ink::Muted, " \u{b7} ");
            line.push(ink, &detail);
        }
        Some(line.clip(cols))
    }

    /// The model's own list with its evidence, from the last item before the
    /// first open one. It leaves once nothing is open and the work is over.
    fn list(&self, cols: usize, room: usize) -> Vec<Line> {
        let list = &self.session.list;
        let open = list.iter().position(|part| !part.done);
        let room = room.min(PARTS);
        if room == 0 || open.is_none() && self.session.run.is_none() {
            return vec![];
        }
        let last = list.len().saturating_sub(room);
        let first = open.unwrap_or(last).saturating_sub(1).min(last);
        let line = |text: &str| printable(text).replace('\n', " ");
        let mut rows: Vec<_> = list[first..]
            .iter()
            .take(room)
            .map(|part| {
                let (mark, ink) = match part.done {
                    true => ("\u{2713} ", Ink::Muted),
                    false => ("\u{25cb} ", Ink::Text),
                };
                let mut row = Line::new(ink, mark).with(ink, line(&part.text));
                if !part.evidence.trim().is_empty() {
                    row.push(Ink::Muted, &format!(" \u{b7} {}", line(&part.evidence)));
                }
                row.clip(cols)
            })
            .collect();
        let hidden = list.len() - rows.len();
        if let Some(last) = rows.last_mut().filter(|_| hidden > 0) {
            *last = last.clip(cols.saturating_sub(12));
            last.push(Ink::Muted, &format!("  +{hidden} more"));
        }
        rows
    }

    /// Messages that wait for the end of the work, the next one first.
    fn tray(&self, cols: usize) -> Vec<Line> {
        const LABEL: &str = "Queued: ";
        let sent = self.session.queued.iter().map(|queued| &queued.text);
        let held = self.held.iter().map(|draft| &draft.text);
        let queued: Vec<_> = sent.chain(held).collect();
        let mut rows: Vec<_> = queued
            .iter()
            .take(TRAY)
            .enumerate()
            .map(|(n, text)| {
                let label = if n == 0 { LABEL } else { "        " };
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                Line::new(Ink::Muted, label).with(Ink::Text, text)
            })
            .collect();
        if let (Some(last), Some(more @ 1..)) = (rows.last_mut(), queued.len().checked_sub(TRAY)) {
            *last = last.clip(cols.saturating_sub(12));
            last.push(Ink::Muted, &format!("  +{more} more"));
        }
        rows.iter().map(|row| row.clip(cols)).collect()
    }

    /// What stands between the conversation and the composer, in at most `room`
    /// rows. The engines give way first, then the model's list, then the workers.
    fn above_composer(&self, cols: usize, room: usize, wide: bool) -> Vec<Line> {
        let mut rows = Vec::new();
        rows.extend(self.live(cols));
        let tray = self.tray(cols);
        let mut free = room.saturating_sub(rows.len() + tray.len());
        if wide {
            rows.extend(self.list(cols, free));
        } else {
            if let Some(workers) = panel::workers(&self.session, cols).filter(|_| free > 0) {
                rows.push(workers);
                free -= 1;
            }
            let list = self.list(cols, free);
            free -= list.len();
            rows.extend(list);
            let engines = if self.debug && self.picker.is_none() {
                panel::brief(&self.session, cols)
            } else {
                vec![]
            };
            if engines.len() <= free {
                rows.extend(engines);
            }
        }
        rows.extend(tray);
        // The newest rows stand closest to the composer.
        rows.drain(..rows.len().saturating_sub(room));
        rows
    }

    /// Put the conversation in the rows above `bottom`.
    fn conversation(&mut self, frame: &mut Frame, bottom: usize) {
        let room = frame.split.saturating_sub(MARGIN * 2);
        let mut view = self.session.log.view(room, bottom);
        // The selection follows the rows that came under the pointer.
        if let Some(grip) = self.grip.as_mut().filter(|grip| grip.moved) {
            grip.moved = false;
            let row = grip.row.min(bottom.saturating_sub(1));
            self.session.log.stretch(row, grip.column, MARGIN);
            view = self.session.log.view(room, bottom);
        }
        self.regions.rows = bottom;
        for (row, line) in frame.rows.iter_mut().zip(view) {
            if line.tint {
                row.left = line.band(frame.split);
            } else {
                row.x = MARGIN;
                row.left = line.clip(room);
            }
        }
    }

    /// The way back to the latest message, in the free row below the conversation.
    fn way_back(&mut self, frame: &mut Frame, at: usize) {
        if self.session.log.scroll == 0 {
            return;
        }
        let mut line = Line::new(Ink::Accent, "\u{2193} Jump to latest");
        let new = self.session.log.unseen;
        if new > 0 {
            let unit = if new == 1 { "message" } else { "messages" };
            line.push(Ink::Mark, &format!(" \u{b7} {new} new {unit}"));
        }
        let line = line.clip(frame.split.saturating_sub(MARGIN * 2));
        let x = (frame.split - line.width()) / 2;
        self.regions.latest = Some((at, x..x + line.width()));
        frame.rows[at].x = x;
        frame.rows[at].left = line;
    }

    /// Put the board, or the files it lists, beside the conversation in the rows
    /// above `bottom`.
    fn side_panel(&mut self, frame: &mut Frame, cols: usize, bottom: usize) {
        let ink = if self.dragging {
            Ink::Accent
        } else {
            Ink::Muted
        };
        let rail = Line::new(ink, "\u{2502}  ");
        let focus = Line::new(Ink::Accent, "\u{276f}  ");
        let room = cols.saturating_sub(frame.split + rail.width() + 1);
        let side = if self.in_files {
            self.files.rows(room, bottom)
        } else {
            let mut board =
                panel::board(&self.session, &self.folder, &self.files, self.debug, room);
            self.board_scroll = self.board_scroll.min(board.len().saturating_sub(bottom));
            board.drain(..self.board_scroll);
            board
        };
        let mut side = side.into_iter();
        for (n, row) in frame.rows.iter_mut().take(bottom).enumerate() {
            let focused = self.in_files && n == 0;
            row.right = if focused { &focus } else { &rail }.clone();
            row.right.append(&side.next().unwrap_or_default());
        }
        self.regions.board = bottom;
    }

    fn source(&self) -> Source<'_> {
        let session = &self.session;
        Source {
            model: session.model.as_deref(),
            effort: session.effort.as_deref(),
            next_effort: session.next_effort.as_deref(),
            routes: session.routes.as_deref(),
            sessions: &self.recent,
            session: &session.name,
            skills: session.skills.as_deref().unwrap_or_default(),
            learning: session.learning_skills(),
        }
    }

    /// Let the open sheet act on what it shows.
    fn with_picker<T>(&mut self, act: impl FnOnce(&mut Picker, &Source) -> T) -> Option<T> {
        let mut picker = self.picker.take()?;
        let done = act(&mut picker, &self.source());
        self.picker = Some(picker);
        Some(done)
    }

    fn open_picker(&mut self, kind: Kind) -> Outcome {
        self.in_files = false;
        self.with_message = false;
        self.picker = Some(Picker::new(kind));
        let request = match kind {
            Kind::Model => {
                self.session.wants_models = true;
                None
            }
            Kind::Skill => self.session.learn_skills(),
            Kind::Effort | Kind::Session => None,
        };
        request.map_or(Outcome::Done, Outcome::Sent)
    }

    /// The sheet stays open while nothing could be applied.
    fn decided(&mut self, act: Act) -> Option<Request> {
        let request = match act {
            Act::Stay => return None,
            Act::Close => {
                self.picker = None;
                return None;
            }
            Act::Change {
                model: None,
                effort: Some(effort),
                provider: None,
            } => {
                // It waits for the end of the work by itself.
                self.session.want_effort(&effort);
                self.picker = None;
                return self.session.send_effort();
            }
            Act::Change {
                model,
                effort,
                provider,
            } => self.session.change_model(model, effort, provider),
            Act::Open(id) => self.resume(id),
            Act::Skill(name) if self.with_message => {
                let request = self.session.use_skill(name, self.editor.text());
                if request.is_some() {
                    self.put_away();
                }
                request
            }
            Act::Skill(name) if self.session.run.is_none() => {
                self.session.workflow(&format!("/skill {name}"))
            }
            Act::Skill(_) => None,
        };
        if request.is_some() {
            self.picker = None;
        } else if let Some(picker) = &mut self.picker {
            picker.note = Some(if self.session.run.is_some() {
                "Stop the work first, with Ctrl+C."
            } else {
                "Not ready yet. Try again in a moment."
            });
        }
        request
    }

    /// Remember what the composer holds, and start over.
    fn put_away(&mut self) {
        self.session.history.push(self.editor.draft());
        self.editor.clear();
    }

    /// Text that is selected in the conversation or in the composer.
    fn selected(&mut self) -> Option<String> {
        let typed = || Some(self.editor.text()[self.editor.selection()?].to_owned());
        let typed = typed();
        self.session.log.selected().or(typed)
    }

    fn say(&mut self, ink: Ink, text: impl AsRef<str>) {
        let line = Line::new(ink, text.as_ref().replace('\n', " "));
        self.said = Some((line, self.session.now + SAID));
    }

    /// What time alone changes. Returns whether the screen looks different now.
    pub fn tick(&mut self) -> bool {
        let now = self.session.now;
        let over = self.said.take_if(|(_, until)| now >= *until).is_some();
        let rows = self.regions.rows;
        let Some(grip) = self.grip.as_mut() else {
            return over;
        };
        let up = grip.row == 0;
        let edge = up || grip.row >= rows;
        if !edge || !self.session.log.selecting() || now < grip.crept + CREEP {
            return over;
        }
        let scroll = &mut self.session.log.scroll;
        if !up && *scroll == 0 {
            return over;
        }
        *scroll = if up { *scroll + 1 } else { *scroll - 1 };
        grip.crept = now;
        grip.moved = true;
        true
    }

    /// Mark words of the conversation while the left button is held, and copy them
    /// once it is let go.
    pub fn select(&mut self, kind: MouseEventKind, column: usize, row: usize) {
        let Regions { rows, split, .. } = self.regions;
        match kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.session.log.deselect();
                self.grip = None;
                if row < rows && column < split {
                    self.session.log.press(row, column, MARGIN);
                    self.grip = Some(Grip {
                        column,
                        row,
                        crept: self.session.now,
                        moved: false,
                    });
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(grip) = &mut self.grip {
                    (grip.column, grip.row) = (column.min(split.saturating_sub(1)), row);
                    let row = row.min(rows.saturating_sub(1));
                    self.session.log.stretch(row, grip.column, MARGIN);
                }
            }
            MouseEventKind::Up(MouseButton::Left) if self.grip.take().is_some() => {
                self.copies = self.session.log.selected().or(self.copies.take());
            }
            _ => (),
        }
    }

    /// Ctrl+C. Selected text is copied and let go. Without any, it stops work, then closes what is open, then clears the input, and
    /// only then asks to leave.
    pub fn interrupt(&mut self) -> Option<Request> {
        if let Some(text) = self.selected() {
            self.copies = Some(text);
            self.session.log.deselect();
            self.editor.deselect();
            return None;
        }
        if self.session.run.is_some() {
            self.leaving = None;
            return self.session.stop_or_close();
        }
        if self.picker.take().is_some() || std::mem::take(&mut self.in_files) {
            self.leaving = None;
            return None;
        }
        let choices = self.choices();
        if !choices.usage && self.menu_open(&choices) {
            self.menu.dismiss();
            return None;
        }
        if !self.editor.text().is_empty() {
            self.session.history.push(self.editor.draft());
            self.editor.erase();
            self.leaving = Some(String::new());
            return None;
        }
        self.leave()
    }

    /// Leaving takes a second key.
    fn leave(&mut self) -> Option<Request> {
        let asked = self.leaving.take();
        let text = self.editor.text();
        if !self.session.waiting() && asked.as_deref() != Some(text) {
            self.leaving = Some(text.into());
            return None;
        }
        self.session.request_close(Next::Exit)
    }

    /// Think one level less or more from the next answer on.
    fn turn_effort(&mut self, more: bool) -> Option<Request> {
        self.session.model.as_ref()?;
        let level = Picker::beside(&self.source(), more)?;
        self.session.want_effort(level);
        self.session.send_effort()
    }

    pub fn click(&mut self, column: usize, row: usize) {
        if self.session.question().is_some() || column >= self.regions.split {
            return;
        }
        if let Some((latest, cells)) = &self.regions.latest
            && *latest == row
            && cells.contains(&column)
        {
            self.session.log.scroll = 0;
            return;
        }
        let (status, cells) = &self.regions.effort;
        if *status == row && cells.contains(&column) {
            if self.picker.take_if(|p| p.kind == Kind::Effort).is_none() {
                self.open_picker(Kind::Effort);
            }
            return;
        }
        self.with_picker(|picker, _| picker.click(column, row));
    }

    /// Move only what is under the pointer.
    pub fn wheel(&mut self, column: usize, row: usize, up: bool) {
        let Regions {
            rows, split, board, ..
        } = self.regions.clone();
        let sheet = self.picker.as_ref().is_some_and(|p| p.covers(row));
        if sheet && self.session.question().is_none() && column < split {
            self.with_picker(|picker, source| picker.wheel(column, row, up, source));
            return;
        }
        let by = |at: usize, back: bool| {
            if back {
                at.saturating_sub(NOTCH)
            } else {
                at.saturating_add(NOTCH)
            }
        };
        if column >= split {
            if row >= board {
            } else if self.in_files {
                let rows = NOTCH as isize;
                self.files.scroll(if up { -rows } else { rows });
            } else {
                self.board_scroll = by(self.board_scroll, up);
            }
        } else if row < rows {
            self.session.log.scroll = by(self.session.log.scroll, !up);
            if let Some(grip) = &mut self.grip {
                grip.moved = true;
            }
        } else if self.session.question().is_some() {
            // Reading the whole question comes before any answer.
            let key = if up { KeyCode::Up } else { KeyCode::Down };
            for _ in 0..NOTCH {
                self.session.answer(key);
            }
        }
    }

    /// Whether the pointer holds the divider. Pressing it, or a column next to
    /// it, picks it up, and moving it then sets the width of the board.
    pub fn drag(&mut self, kind: MouseEventKind, column: usize, row: usize) -> bool {
        let Regions {
            split, cols, board, ..
        } = self.regions.clone();
        match kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.dragging = row < board && column.abs_diff(split) <= 1;
                self.dragging
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => {
                self.sidebar = Some(cols.saturating_sub(column));
                self.sidebar = Some(self.sidebar(cols));
                true
            }
            MouseEventKind::Up(MouseButton::Left) => std::mem::take(&mut self.dragging),
            _ => false,
        }
    }

    /// The columns of the composer and its brackets.
    fn area(&self, cols: usize) -> usize {
        if self.opening() {
            cols.min(100)
        } else if self.wide(cols) {
            cols - self.sidebar(cols)
        } else {
            cols
        }
    }

    pub fn frame(&mut self, cols: usize, height: usize) -> Frame {
        let mut frame = Frame {
            split: cols,
            ..Frame::default()
        };
        frame.rows.resize_with(height, Row::default);
        let opening = self.opening();
        let wide = self.wide(cols);
        self.regions = Regions {
            split: cols,
            cols,
            ..Regions::default()
        };
        if let Some(question) = self.session.question() {
            let asked = question.rows(cols, height);
            let bottom = height.saturating_sub(asked.len());
            frame.cursor = question.cursor.map(|(x, y)| (x, bottom + y));
            for (row, line) in frame.rows[bottom..].iter_mut().zip(asked) {
                row.left = line;
            }
            // The rows above keep their width, so nothing rewraps after the answer.
            if wide {
                frame.split = cols - self.sidebar(cols);
                self.regions.split = frame.split;
                self.side_panel(&mut frame, cols, bottom);
            }
            self.conversation(&mut frame, bottom);
            return frame;
        }
        if height < 3 || cols < 10 {
            if let Some(row) = frame.rows.first_mut() {
                row.left = Line::new(Ink::Text, "Enlarge window").clip(cols);
            }
            return frame;
        }
        if !wide || !self.files.available() {
            self.in_files = false;
        }
        if wide {
            frame.split = cols - self.sidebar(cols);
        }
        self.regions.split = frame.split;
        let area = self.area(cols);
        let x = (frame.split - area) / 2;
        let layout = self.editor.layout(area - 4);
        let (cursor, column) = (layout.row, layout.column);
        let count = layout.rows.len().min(height - 2);
        let first = (cursor + 1).saturating_sub(count);
        // The composer ends above this row. The status always has the last one.
        let mut bottom = height - 1;
        let choices = self.choices();
        let open = !self.in_files && self.picker.is_none() && self.menu_open(&choices);
        if opening {
            let jobs = self.recent.len().min(3);
            let list = if jobs > 0 { jobs + 1 } else { 0 };
            // The logo, a blank row, the title and another blank row.
            let block = |logo: &[&str]| logo.len() + 3 + count + list;
            let fits = |logo: &&&[&str]| {
                block(logo) + 2 <= height && cols >= if **logo == LARGE { 100 } else { 24 }
            };
            if let Some(logo) = [LARGE, SMALL].iter().find(fits) {
                let top = (height - 1 - block(logo)) / 2;
                let title = top + logo.len() + 1;
                let art = logo.iter().enumerate().map(|(n, text)| (top + n, *text));
                for (y, text) in art.chain([(title, TITLE)]) {
                    let line = Line::new(Ink::Mark, text);
                    frame.rows[y].x = (cols - line.width()) / 2;
                    frame.rows[y].left = line;
                }
                bottom = title + 2 + count;
                for (n, session) in self.recent.iter().take(jobs).enumerate() {
                    let row = &mut frame.rows[bottom + 1 + n];
                    let when = format!("   {}", session.when_and_where());
                    let room = (area - MARGIN * 2).saturating_sub(5 + when.len());
                    row.x = x + MARGIN;
                    row.left = Line::new(Ink::Accent, format!("F{}", n + 1))
                        .with(Ink::Text, "   ")
                        .with(
                            Ink::Text,
                            Line::new(Ink::Text, session.title()).clip(room).text(),
                        )
                        .with(Ink::Muted, when)
                        .clip(area - MARGIN * 2);
                }
            }
        }
        // The menu goes below a centered composer, and above one at the bottom,
        // where the conversation moves up for it.
        let (above, below) = (bottom - count, height - 1 - bottom);
        let under = opening && below >= MENU_BELOW && self.picker.is_none();
        // One row of the conversation stays in sight, and one apart from it.
        let room = above.saturating_sub(if opening { 0 } else { 2 });
        let sheet = self.with_picker(|picker, source| picker.rows(source, area, room));
        let mut filter = None;
        let menu = if let Some(sheet) = sheet {
            filter = Some(sheet.cursor);
            sheet.rows
        } else if open {
            let room = if under { below } else { above };
            self.menu.rows(&choices, area, room)
        } else {
            vec![]
        };
        let start = if under { bottom } else { above - menu.len() };
        if !opening {
            // The conversation keeps at least half of what is left.
            let room = frame.split.saturating_sub(MARGIN * 2);
            let extras = self.above_composer(room, start / 2, wide);
            // The sheet has its own heading. One free row sets it apart.
            let apart = usize::from(self.picker.is_some() && !extras.is_empty());
            // One free row keeps the text apart from whatever stands below it. A
            // window too short for both keeps a row of text above the composer.
            let end = start.saturating_sub(extras.len() + apart);
            let least = if menu.is_empty() && extras.is_empty() {
                2
            } else {
                1
            };
            let gap = usize::from(end >= least);
            for (row, line) in frame.rows[end..].iter_mut().zip(extras) {
                row.x = MARGIN;
                row.left = line;
            }
            self.conversation(&mut frame, end - gap);
            if gap > 0 {
                self.way_back(&mut frame, end - gap);
            }
        } else if !menu.is_empty() {
            // Never show half a logo or half a list of sessions beside it.
            let covered = if under { bottom..height - 1 } else { 0..above };
            frame.rows[covered].fill_with(Row::default);
            if self.picker.is_some() {
                frame.rows[bottom..height - 1].fill_with(Row::default);
            }
        }
        if let Some(picker) = &mut self.picker {
            picker.place(x, start, menu.len());
        }
        for (row, line) in frame.rows[start..].iter_mut().zip(menu) {
            row.left = line;
            row.x = x;
        }
        for n in 0..count {
            let text = if self.editor.text().is_empty() {
                Line::new(Ink::Muted, self.placeholder())
            } else {
                layout.line(first + n, area - 4)
            };
            let mut line = Line::new(Ink::Accent, "( ");
            line.append(&text.band(area - 4));
            line.push(Ink::Accent, " )");
            let row = &mut frame.rows[bottom - count + n];
            row.x = x;
            row.left = line.band(area);
        }
        let (status, effort) = self.status(frame.split - MARGIN * 2);
        self.regions.effort = (height - 1, effort.start + MARGIN..effort.end + MARGIN);
        frame.rows[height - 1].x = MARGIN;
        frame.rows[height - 1].left = status;
        frame.cursor = match filter {
            // The sheet has the keys. Without a filter there is nothing to type.
            Some(place) => place.map(|(column, row)| (x + column, start + row)),
            None if self.in_files => None,
            None => Some((x + 2 + column, bottom - count + cursor - first)),
        };
        if wide {
            self.side_panel(&mut frame, cols, height);
        }
        frame
    }

    fn resume(&mut self, id: String) -> Option<Request> {
        if !crate::valid_id(&id) {
            self.session
                .log
                .notice("Use /open followed by a session ID.");
            return None;
        }
        if id == self.session.name {
            self.session.log.notice("That conversation is open here.");
            return None;
        }
        self.session.request_close(Next::Open(id))
    }

    /// `/resume` takes only what `/sessions` lists. `/open` can also name a new
    /// session, as `--session` does. Like `psyche resume`, a selector that two
    /// conversations match opens neither.
    fn find(&self, wanted: &str) -> Vec<&Recent> {
        self.recent.iter().filter(|s| s.is(wanted)).collect()
    }

    /// `fresh` says that the list was read for this line.
    fn resume_listed(&mut self, text: &str, wanted: &str, fresh: bool) -> Outcome {
        if wanted.is_empty() {
            self.job = Some(Job::Sessions { print: false });
            return self.open_picker(Kind::Session);
        }
        let found = self.find(wanted);
        if let [one] = found[..] {
            let id = one.id.clone();
            return self.resume(id).into();
        }
        let none = found.is_empty();
        if none && !fresh {
            self.job = Some(Job::Sessions { print: false });
            self.lookup = Some(text.into());
            return Outcome::Kept;
        }
        self.notice(if none {
            format!("No conversation matches {wanted}. Use /sessions to list them.")
        } else {
            format!("More than one conversation matches {wanted}. Use /sessions to see their IDs.")
        })
    }

    /// Show what a job found. A `/resume` that waited for the list goes on,
    /// unless the person has changed the line or started work since.
    pub fn finished(&mut self, work: Finished) -> Option<Request> {
        if let Finished::Copied(copied) = work {
            match copied {
                Copied::Done { characters: 1 } => self.say(Ink::Added, "Copied 1 character"),
                Copied::Done { characters } => {
                    self.say(Ink::Added, format!("Copied {characters} characters"));
                }
                // It never says whether it did.
                Copied::Ask(_) => self.say(Ink::Waiting, "Asked the terminal to copy"),
                Copied::Failed(cause) => {
                    self.say(Ink::Failed, format!("Not copied ({})", printable(&cause)));
                }
            }
            return None;
        }
        let listed = matches!(work, Finished::Sessions(..));
        let failed = matches!(work, Finished::Sessions(Err(_), _));
        let text = self.lookup.take_if(|_| listed);
        let text = text.filter(|text| text == self.editor.text() && self.session.run.is_none());
        self.report(work, text.is_some());
        let text = text.filter(|_| !failed)?;
        let wanted = text
            .split_once(char::is_whitespace)
            .map_or("", |(_, id)| id);
        match self.resume_listed(&text, wanted.trim(), true) {
            Outcome::Sent(request) => {
                self.put_away();
                Some(request)
            }
            Outcome::Done | Outcome::Kept => None,
        }
    }

    fn report(&mut self, work: Finished, asked: bool) {
        let log = &mut self.session.log;
        match work {
            Finished::Sessions(Ok(sessions), print) => {
                if print {
                    log.sheet(sessions::sheet(&sessions, &self.session.name));
                }
                self.recent = sessions;
            }
            Finished::Sheet(Ok(rows)) => log.sheet(rows),
            Finished::Said(Ok(text)) => log.notice(text),
            Finished::Sheet(Err(cause)) | Finished::Said(Err(cause)) => log.failure(cause),
            Finished::Sessions(Err(cause), print) => {
                if print || asked {
                    log.failure(cause);
                }
            }
            // `finished` has shown it.
            Finished::Copied(_) => (),
        }
    }

    /// The name of a command that is being typed inside a message. A path or an
    /// address has more before its slash or another slash after it.
    fn inline(&self) -> Option<&str> {
        let typed = self.editor.typed_before();
        let name = typed.rsplit(char::is_whitespace).next()?;
        let before = self.editor.before();
        let before = &before[..before.len() - name.len()];
        let apart = |c: Option<char>| c.is_none_or(char::is_whitespace);
        let found = name.starts_with('/')
            && !name[1..].contains('/')
            && apart(before.chars().next_back())
            && apart(self.editor.after().chars().next())
            && self.editor.selection().is_none();
        found.then_some(name)
    }

    /// Whether the menu shows for what is being typed.
    fn menu_open(&mut self, choices: &Choices) -> bool {
        let text = self.editor.text();
        let word = if choices.inline {
            self.inline().unwrap_or_default()
        } else {
            text
        };
        let word = word.to_owned();
        self.menu.open(&word, choices)
    }

    fn choices(&self) -> Choices {
        let running = self.session.run.is_some();
        let all = self.command_choices();
        match self.inline().filter(|_| all.rows.is_empty()) {
            Some(name) => commands::inline(name, running),
            None => all,
        }
    }

    /// A message that opens with a folded paste is no command.
    fn command_choices(&self) -> Choices {
        if self.editor.opens_folded() {
            return Choices::default();
        }
        commands::choices(
            self.editor.text(),
            &Known {
                running: self.session.run.is_some(),
                sessions: &self.recent,
                current: &self.session.name,
                skills: self.session.skills.as_deref().unwrap_or_default(),
            },
        )
    }

    /// Keys of the open menu. `None` passes the key on to the composer.
    fn choose(&mut self, key: KeyEvent) -> Option<Option<Request>> {
        use KeyCode::*;
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        if !ctrl && !key.modifiers.is_empty() {
            return None;
        }
        let choices = self.choices();
        if key.code == Tab && !choices.rows.is_empty() {
            self.menu.show();
        }
        if !self.menu_open(&choices) {
            return None;
        }
        match key.code {
            Up | Down if !ctrl && !choices.usage => self.menu.step(&choices, key.code == Down),
            Char(c @ ('p' | 'n')) if ctrl => self.menu.step(&choices, c == 'n'),
            Esc if !ctrl => self.menu.dismiss(),
            Tab if !ctrl && choices.inline => self.menu.step(&choices, true),
            Tab if !ctrl => {
                let choice = self.menu.choice(&choices);
                if let Some(choice) = choice.or(choices.rows.first()).filter(|_| !choices.usage) {
                    let space = if choice.more { " " } else { "" };
                    self.editor.set(&*format!("{}{space}", choice.fill));
                }
                return Some(self.session_skills());
            }
            Enter if !ctrl => {
                let choice = self.menu.choice(&choices)?;
                if choices.inline {
                    return Some(self.run_inline(&choice.fill));
                }
                let typed =
                    self.editor.text() == choice.fill || commands::opens_sheet(&choice.fill);
                if choice.more && (choice.needs || !typed) {
                    self.editor.set(&*format!("{} ", choice.fill));
                    return Some(self.session_skills());
                }
                self.editor.set(&*choice.fill);
                return None;
            }
            _ => return None,
        }
        Some(None)
    }

    /// Run a command from inside a message. Only its name leaves the text.
    fn run_inline(&mut self, name: &str) -> Option<Request> {
        let typed = self.inline().map_or(0, str::len);
        let outcome = match name {
            "/model" => self.open_picker(Kind::Model),
            "/effort" => self.open_picker(Kind::Effort),
            "/skill" => {
                let outcome = self.open_picker(Kind::Skill);
                self.with_message = true;
                outcome
            }
            "/copy" => self.copy(""),
            name => self.session.workflow(name).into(),
        };
        let request = match outcome {
            Outcome::Kept => return None,
            Outcome::Sent(request) => Some(request),
            Outcome::Done => None,
        };
        self.editor.take_back(typed);
        request
    }

    /// The menu needs the names once somebody starts to type one.
    fn session_skills(&mut self) -> Option<Request> {
        let typing = self.editor.text().starts_with("/skill ");
        typing.then(|| self.session.learn_skills()).flatten()
    }

    fn notice(&mut self, text: impl Into<String>) -> Outcome {
        self.session.log.notice(text);
        Outcome::Kept
    }

    /// A line that starts like a command but is none. It could still be meant
    /// as a message, so the next Enter sends it.
    fn doubt(&mut self, text: &str, when: When, why: String) -> Outcome {
        if self.unsure.take().as_deref() == Some(text) {
            return self.session.submit(text, when).into();
        }
        self.unsure = Some(text.into());
        self.notice(format!("{why} Press Enter again to send it as a message."))
    }

    fn unknown(&mut self, text: &str, when: When, word: &str, args: &str) -> Outcome {
        let name = &word[1..];
        let plain = |b: u8| b.is_ascii_lowercase() || b"-_".contains(&b);
        let plain = !name.is_empty() && name.bytes().all(plain);
        let near = commands::near(word);
        let skills = self.session.skills.iter().flatten();
        let skill = skills.map(|skill| &skill.name).any(|skill| skill == name);
        match near {
            Some(near) if plain => self.doubt(
                text,
                when,
                format!("Unknown command {word}. Did you mean {near}?"),
            ),
            _ if plain && skill => self.doubt(
                text,
                when,
                format!("Use /skill {name} to give the model that skill."),
            ),
            _ if plain && args.is_empty() => self.doubt(
                text,
                when,
                format!("Unknown command {word}. Type / to choose one, or /help to list them."),
            ),
            // A path or a sentence that happens to start with a slash.
            _ => self.session.submit(text, when).into(),
        }
    }

    /// Nobody sees what a folded paste starts with, so it never runs a command.
    fn enter(&mut self, draft: &Draft, when: When) -> Outcome {
        if draft.opens_folded() {
            return self.session.submit(&draft.text, when).into();
        }
        self.line(&draft.text, when)
    }

    /// `when` is for a plain message during a run.
    fn line(&mut self, text: &str, when: When) -> Outcome {
        if !text.starts_with('/') {
            // `dwsw TEXT` opens the door too, but never redirects active work.
            let door = self.session.run.is_none() && psys::lines::slashless(text, 1).is_some();
            return if door {
                self.session.workflow(text)
            } else {
                self.session.submit(text, when)
            }
            .into();
        }
        let (word, args) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let args = args.trim();
        let Some(command) = commands::find(word) else {
            return self.unknown(text, when, word, args);
        };
        if command.hint.is_empty() && !args.is_empty() {
            return self.doubt(text, when, format!("{word} takes no text."));
        }
        let running = self.session.run.is_some();
        let leaves = command.name == "/exit" && !self.session.busy();
        if !command.available(running) && !leaves {
            return self.notice(if running {
                format!("Stop the work before using {word}. Use /stop or Ctrl+C.")
            } else {
                "Already idle.".into()
            });
        }
        if command.needs_text() && args.is_empty() {
            return self.notice(format!("Use {word} {}.", command.hint));
        }
        match command.name {
            "/new" => self.session.request_close(Next::New).into(),
            "/exit" => self.session.request_close(Next::Exit).into(),
            "/stop" => self.session.stop_or_close().into(),
            "/resume" if word == "/open" && !args.is_empty() => self.resume(args.into()).into(),
            "/resume" => self.resume_listed(text, args, false),
            "/fork" => {
                let id = Some(args).filter(|id| !id.is_empty());
                if id.is_some_and(|id| !crate::valid_id(id) || id.len() > 111) {
                    return self.notice(
                        "Use /fork alone, or with a new ID of letters, digits, hyphens or underscores.",
                    );
                }
                let next = Next::Fork(id.map(Into::into));
                self.session.request_close(next).into()
            }
            "/sessions" => {
                self.job = Some(Job::Sessions { print: true });
                Outcome::Done
            }
            "/cache" => {
                self.job = Some(Job::Cache);
                Outcome::Done
            }
            "/accounts" if args.is_empty() => {
                let active = self.session.provider.clone();
                self.job = Some(Job::Accounts { active });
                Outcome::Done
            }
            "/accounts" => {
                let words = accounts::chosen(args);
                self.job = Some(Job::Account(
                    std::iter::once("accounts".into()).chain(words).collect(),
                ));
                Outcome::Done
            }
            "/login" => self.sign_in(args),
            "/logout" => {
                let words = accounts::named(args);
                self.job = Some(Job::Account(
                    std::iter::once("logout".into()).chain(words).collect(),
                ));
                Outcome::Done
            }
            "/help" => {
                self.session.log.sheet(commands::help());
                Outcome::Done
            }
            "/copy" => self.copy(args),
            "/debug" => {
                self.debug = match args {
                    "" => !self.debug,
                    "on" => true,
                    "off" => false,
                    _ => return self.notice("Use /debug, /debug on or /debug off."),
                };
                self.board_scroll = 0;
                Outcome::Done
            }
            "/model" if args.is_empty() => self.open_picker(Kind::Model),
            "/effort" if args.is_empty() => self.open_picker(Kind::Effort),
            // Core takes it between two runs, so it waits for the end of this one.
            "/effort" if running && !args.contains(char::is_whitespace) => {
                self.session.want_effort(args);
                Outcome::Done
            }
            "/skill" if args.is_empty() => self.open_picker(Kind::Skill),
            "/interrupt" => self.session.submit(args, When::Interrupt).into(),
            "/follow" => self.session.submit(args, When::Follow).into(),
            name => {
                let show = match name {
                    "/status" => Some(Reply::Status),
                    "/history" => Some(Reply::History),
                    "/rules" | "/rule" | "/correct" | "/case" | "/contacts" | "/undecided"
                    | "/decide" | "/spaces" => Some(Reply::Whole),
                    _ => None,
                };
                let request = self.session.workflow(text);
                if let (Some(request), Some(show)) = (&request, show) {
                    self.session.show(request, show);
                }
                request.into()
            }
        }
    }

    /// Copy the last answer in Markdown as the model wrote it, or its code.
    fn copy(&mut self, what: &str) -> Outcome {
        let log = &self.session.log;
        let (found, none) = match what {
            "" => (
                log.last_answer().map(str::to_owned),
                "There is no answer to copy yet.",
            ),
            "code" => (log.last_code(), "No answer has a block of code yet."),
            _ => return self.notice("Use /copy, or /copy code for the last block of code."),
        };
        match found {
            Some(text) => self.copies = Some(text),
            None => self.session.log.notice(none),
        }
        Outcome::Done
    }

    fn sign_in(&mut self, args: &str) -> Outcome {
        let mut words = accounts::named(args).into_iter();
        let provider = words.next().and_then(|name| Provider::parse(&name));
        let Some(provider) = provider else {
            // It could be a key, so it is neither repeated nor sent.
            return self.notice(format!(
                "Choose {}. For an API key, run psyche key set NAME in another terminal.",
                Provider::ALL.map(Provider::name).join(", ")
            ));
        };
        let account = words.next();
        if provider == Provider::Antigravity {
            return self.notice(
                "This client asks for a pasted code. Run psyche login antigravity in another terminal.",
            );
        }
        self.session.log.notice(match provider {
            Provider::Claude => format!(
                "Its page opens in a browser on this computer. Without one, run psyche login claude{} in another terminal.",
                account.iter().map(|a| format!(" {a}")).collect::<String>()
            ),
            provider => format!("Signing in to {}.", provider.name()),
        });
        self.job = Some(Job::Login { provider, account });
        Outcome::Done
    }

    /// Show what a sign-in says. Returns the last words once it ended.
    pub fn login(&mut self, step: Step) -> Option<&'static str> {
        match step {
            Step::Says(line) => {
                self.session.log.notice(line);
                None
            }
            Step::Ended(true) => Some("The sign-in is complete. /accounts shows it."),
            Step::Ended(false) => Some("The sign-in did not finish."),
        }
    }

    /// Enter the next line that waited for the conversation to open.
    pub fn release(&mut self) -> Option<Request> {
        if !self.session.settled() || !self.session.accepts() {
            return None;
        }
        let draft = self.held.pop_front()?;
        // Nobody saw the work that may already go on, so it is not redirected.
        match self.enter(&draft, When::Follow) {
            Outcome::Sent(request) => Some(request),
            Outcome::Done => None,
            Outcome::Kept => {
                self.restore(draft);
                None
            }
        }
    }

    /// Put a line back in front of what was typed since.
    fn restore(&mut self, draft: Draft) {
        self.editor.set(draft.above(self.editor.draft()));
    }

    /// Everything that was written here and never sent.
    pub fn draft(mut self) -> Editor {
        while let Some(draft) = self.held.pop_back() {
            self.restore(draft);
        }
        self.editor
    }

    pub fn paste(&mut self, text: &str) {
        self.leaving = None;
        if self.session.question().is_none() && self.picker.is_some() {
            self.with_picker(|picker, _| picker.paste(text));
            return;
        }
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if let Some(question) = self.session.question() {
            // The reason is read before it is sent, so nothing in it is folded.
            if let Some(note) = question.note() {
                note.insert(&text);
            }
        } else if !self.in_files {
            self.editor.paste(&text);
            // A name that only came with other text is not meant as a command.
            if self.choices().inline {
                self.menu.dismiss();
            }
        }
    }

    pub fn key(&mut self, key: KeyEvent, cols: usize, height: usize) -> Option<Request> {
        use KeyCode::*;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // Most terminals keep Cmd+C for themselves. It stops nothing, so the
        // selection can stay.
        if key.modifiers == KeyModifiers::SUPER && key.code == Char('c') {
            self.copies = self.selected().or(self.copies.take());
            return None;
        }
        if self.session.log.selecting() && !matches!(key.code, PageUp | PageDown) {
            self.session.log.deselect();
            if key.code == Esc && self.session.question().is_none() {
                return None;
            }
        }
        // Only the very next Enter confirms a held line.
        let text = self.editor.text();
        self.unsure.take_if(|held| held != text);
        if let Some(question) = self.session.question() {
            if question.note().is_some()
                && let Some(edit) = crate::keys::edit(key)
            {
                question.edit(edit);
                return None;
            }
            // Nothing held together with another key is an answer.
            if !key.modifiers.is_empty() {
                return None;
            }
            return self.session.answer(key.code);
        }
        if let Some(act) = self.with_picker(|picker, source| picker.key(key, source)) {
            return self.decided(act);
        }
        if key.modifiers == KeyModifiers::CONTROL && key.code == Char('d') && !self.session.busy() {
            if self.editor.text().trim().is_empty() {
                return self.session.request_close(Next::Exit);
            }
            return self.leave();
        }
        self.leaving = None;
        if key.modifiers == KeyModifiers::ALT
            && let Char(c @ (',' | '.')) = key.code
        {
            return self.turn_effort(c == '.');
        }
        if !self.in_files
            && key.code == End
            && key.modifiers.is_empty()
            && self.editor.text().is_empty()
            && self.session.log.scroll > 0
        {
            self.session.log.scroll = 0;
            return None;
        }
        if !self.in_files
            && let Some(request) = self.choose(key)
        {
            return request;
        }
        let page = height.saturating_sub(3).max(1);
        if self.wide(cols) && self.files.available() && (self.in_files || key.code == Tab) {
            match key.code {
                Tab | Esc if self.in_files => self.in_files = false,
                Tab => self.in_files = true,
                Up => self.files.select(-1),
                Down => self.files.select(1),
                Enter => self.files.open(),
                PageUp => self.files.scroll(-self.files.page_size(height)),
                PageDown => self.files.scroll(self.files.page_size(height)),
                _ => (),
            }
            return None;
        }
        if let Some(edit) = crate::keys::edit(key) {
            let columns = self.area(cols).saturating_sub(4);
            let edge = match edit {
                Edit::Move {
                    to: way @ (Way::Up | Way::Down),
                    select: false,
                } => Some(way == Way::Down).filter(|down| !self.editor.moves(*down, columns)),
                _ => None,
            };
            if let Some(newer) = edge {
                let now = self.editor.draft();
                if let Some(draft) = self.session.history.step(newer, now) {
                    self.editor.set(draft);
                    // The arrows go on through the history, not through a menu.
                    self.menu.dismiss();
                }
                return None;
            }
            self.editor.apply(edit, columns);
            let typed = matches!(edit, Edit::Type(_));
            return typed.then(|| self.session_skills()).flatten();
        }
        match key.code {
            Char('o') if ctrl => self.session.log.toggle(),
            PageUp => self.session.log.scroll = self.session.log.scroll.saturating_add(page),
            PageDown => self.session.log.scroll = self.session.log.scroll.saturating_sub(page),
            F(n @ 1..=3) if self.opening() && self.editor.text().is_empty() => {
                return self.resume(self.recent.get(usize::from(n - 1))?.id.clone());
            }
            Enter => {
                let draft = self.editor.draft();
                // A later line never overtakes an earlier one.
                if (self.session.starting() || !self.held.is_empty())
                    && !draft.text.trim().is_empty()
                {
                    self.put_away();
                    self.held.push_back(draft);
                    return None;
                }
                let sent = match self.enter(&draft, When::Interrupt) {
                    Outcome::Sent(request) => Some(request),
                    Outcome::Done => None,
                    Outcome::Kept => return None,
                };
                self.put_away();
                return sent;
            }
            _ => (),
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::width;
    use crate::session::Close;
    use psys::protocol::{Cost, Event, QuestionReason, Role, WorkMode};

    fn recent(id: &str) -> Recent {
        Recent {
            id: id.into(),
            ..Recent::default()
        }
    }

    #[test]
    fn a_rejected_switch_cannot_redirect_a_later_exit() {
        let mut screen = Screen::default();
        screen.session.name = "current".into();
        screen.editor.insert("/open other");
        let switch = screen.key(KeyCode::Enter.into(), 120, 14).unwrap();
        assert!(matches!(switch, Request::Close { .. }));
        screen
            .session
            .receive(Event::Error {
                id: Some(switch.id()),
                run: None,
                code: "busy".into(),
                cause: "Still running".into(),
            })
            .unwrap();
        assert!(matches!(screen.session.close, Close::Idle));
        let quit = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
        let exit = screen.key(quit, 120, 14).unwrap();
        assert!(matches!(exit, Request::Close { .. }));
        screen
            .session
            .receive(Event::Closed { id: exit.id() })
            .unwrap();
        assert!(matches!(screen.session.close, Close::Confirmed(Next::Exit)));
    }

    #[test]
    fn plan_mode_shows_only_after_core_confirms_it() {
        let mut screen = Screen::default();
        screen.session.name = "current".into();
        let enter = |screen: &mut Screen, text: &str| {
            screen.editor.clear();
            screen.editor.insert(text);
            screen.key(KeyCode::Enter.into(), 120, 14)
        };
        let ask = enter(&mut screen, "/plan").unwrap();
        assert!(matches!(
            ask,
            Request::SetMode {
                mode: WorkMode::Plan,
                ..
            }
        ));
        assert!(!screen.status(120).0.text().contains("PLAN"));
        let mode = |mode| Event::Mode { id: 1, mode };
        screen.session.receive(mode(WorkMode::Plan)).unwrap();
        assert!(screen.status(120).0.text().contains("PLAN    / commands"));
        assert!(matches!(
            enter(&mut screen, "/plan off"),
            Some(Request::SetMode {
                mode: WorkMode::Default,
                ..
            })
        ));
        screen.session.receive(mode(WorkMode::Default)).unwrap();
        assert!(!screen.status(120).0.text().contains("PLAN"));

        assert!(matches!(
            enter(&mut screen, "/skill tdd"),
            Some(Request::UseSkill { skill, .. }) if skill == "tdd"
        ));
        assert!(matches!(
            enter(&mut screen, "/map record {\n\"id\": 1}"),
            Some(Request::Map { .. })
        ));
        let ask = enter(&mut screen, "/fw Why is\nit slow?").unwrap();
        assert!(matches!(
            &ask,
            Request::UseSkill { skill, text: Some(text), .. }
                if skill == "fw" && text == "Why is\nit slow?"
        ));
        // The message is on its way, so nothing else goes out before it lands.
        assert!(enter(&mut screen, "/skills").is_none());
        let accepted = Event::Accepted {
            id: ask.id(),
            run: "r".into(),
            message: "m".into(),
        };
        screen.session.receive(accepted).unwrap();
        assert_eq!(screen.session.run.take().as_deref(), Some("r"));
        // Only the exact words are commands.
        assert!(matches!(
            enter(&mut screen, "/planning is hard"),
            Some(Request::Prompt { .. })
        ));
    }

    #[test]
    fn a_recent_session_opens_only_after_its_matching_close() {
        let mut screen = Screen::default();
        screen.session.name = "current".into();
        screen.recent.push(recent("other"));
        let switch = screen.key(KeyCode::F(1).into(), 120, 14).unwrap();
        screen
            .session
            .receive(Event::Closed {
                id: switch.id() + 1,
            })
            .unwrap();
        assert!(matches!(screen.session.close, Close::Pending { .. }));
        screen
            .session
            .receive(Event::Closed { id: switch.id() })
            .unwrap();
        assert!(matches!(screen.session.close, Close::Confirmed(Next::Open(id)) if id == "other"));
    }

    #[test]
    fn the_opening_is_centered_with_three_shortcuts_and_no_permanent_header() {
        let dir = tempfile::tempdir().unwrap();
        changed_files(dir.path());
        let mut screen = Screen {
            files: Files::scan(dir.path()),
            recent: (1..=5).map(|n| recent(&format!("job{n}"))).collect(),
            ..Screen::default()
        };
        let frame = screen.frame(180, 36);
        let field = frame.rows.iter().find(|line| line.left.tint).unwrap();
        assert_eq!(field.x, 40);
        assert_eq!(field.left.width(), 100);
        for text in [LARGE[0], TITLE] {
            assert!(frame.rows.iter().any(|line| line.left == text));
        }
        // The status keeps the last row, away from the centered block.
        assert!(frame.rows[35].left.text().contains("Waiting..."));
        assert_eq!(
            frame
                .rows
                .iter()
                .filter(|line| line.left.text().contains("job"))
                .count(),
            3
        );
        screen.session.log.notice("First");
        for cols in 120..=165 {
            let frame = screen.frame(cols, 14);
            assert_eq!(frame.rows[0].left, "First");
            assert_eq!(frame.split, split_at(cols));
            assert_eq!(frame.rows[0].right.is_empty(), cols < 140);
            assert!(frame.rows[12].left.tint);
            assert_eq!(frame.cursor, Some((2, 12)));
        }
    }

    #[test]
    fn the_name_stands_alone_and_centered_below_the_mark() {
        let title = Line::new(Ink::Mark, "P   S   Y   C   H   E");
        for (cols, height, logo) in [
            (180, 36, LARGE),
            (100, 24, LARGE),
            (99, 24, SMALL),
            (24, 12, SMALL),
        ] {
            let frame = Screen::default().frame(cols, height);
            let last = Line::new(Ink::Mark, logo[logo.len() - 1]);
            let mark = frame.rows.iter().position(|row| row.left == last).unwrap();
            assert!(frame.rows[mark + 1].left.is_empty());
            let name = &frame.rows[mark + 2];
            assert_eq!(name.left, title);
            assert_eq!(name.x, (cols - 21) / 2);
            // No slogan or greeting before the person speaks.
            assert!(frame.rows[mark + 3].left.is_empty());
            assert!(frame.rows[mark + 4].left.tint);
        }
        // Too narrow or too short for the mark, the composer still opens.
        for (cols, height) in [(23, 24), (24, 11)] {
            let frame = Screen::default().frame(cols, height);
            assert!(frame.rows.iter().all(|row| row.left != title));
            assert!(frame.rows.iter().any(|row| row.left.tint));
        }
    }

    #[test]
    fn composer_grows_upward_and_shrinks_on_submit_in_a_short_window() {
        let mut screen = Screen::default();
        screen.session.name = "test".into();
        screen.session.log.notice("Hello");
        screen.editor.insert("0123456789\nabcdef");
        let frame = screen.frame(12, 5);
        assert_eq!(frame.rows[1].left, "( 01234567 )");
        assert_eq!(frame.rows[3].left, "( abcdef   )");
        let request = screen.key(KeyCode::Enter.into(), 12, 5);
        assert!(matches!(request, Some(Request::Prompt { .. })));
        assert_eq!(screen.frame(12, 5).cursor, Some((2, 3)));
        for h in 0..24 {
            for cols in [0, 1, 9, 10, 17, 18, 60, 121, 159, 160] {
                screen.editor.insert("a\n");
                let frame = screen.frame(cols, h);
                if let Some((x, y)) = frame.cursor {
                    assert!(x < cols && y < h);
                }
            }
        }
    }

    fn reviewing() -> Screen {
        let mut screen = Screen::default();
        screen.session.name = "test".into();
        screen
            .session
            .receive(Event::Permission {
                run: "run".into(),
                seq: 9,
                proposed: 8,
                act: 1,
                revision: 2,
                permission: "p".into(),
                tool: "write".into(),
                arguments: "a\x1b]52;xx\x07b".into(),
                reversible: false,
                reason: QuestionReason::Unknown,
                call: "c".into(),
            })
            .unwrap();
        screen
    }

    #[test]
    fn pasting_a_reason_normalizes_line_breaks_without_touching_the_composer() {
        let mut screen = reviewing();
        screen.editor.insert("unsent");
        screen.frame(160, 8);
        screen.paste("ignored");
        screen.key(KeyCode::Char('r').into(), 160, 8);
        screen.paste("first\r\nsecond\rthird\nlast");
        let frame = screen.frame(160, 8);
        assert_eq!(
            frame.rows[2..6]
                .iter()
                .map(|line| line.left.text().trim())
                .collect::<Vec<_>>(),
            ["first", "second", "third", "last"]
        );
        assert!(matches!(screen.key(KeyCode::Enter.into(), 160, 8),
            Some(Request::Decision { allow: false, refusal_reason: Some(words), .. })
            if words == "first\nsecond\nthird\nlast"));
        assert_eq!(screen.editor.text(), "unsent");
    }

    #[test]
    fn a_folding_key_cannot_move_a_permission_choice() {
        let mut screen = reviewing();
        let frame = screen.frame(160, 8);
        assert!(
            frame
                .rows
                .iter()
                .all(|l| !l.left.text().contains(char::is_control))
        );
        assert!(frame.rows[2].left.text().contains("repeat"));
        assert!(
            screen
                .key(
                    KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
                    160,
                    8
                )
                .is_none()
        );
        assert!(matches!(
            screen.key(KeyCode::Enter.into(), 160, 8),
            Some(Request::Decision { allow: false, .. })
        ));
    }

    #[test]
    fn paging_a_short_preview_never_skips_a_line() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(
            std::process::Command::new("git")
                .env_clear()
                .current_dir(root)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        let text = (1..=20)
            .map(|n| format!("line-{n:02}\n"))
            .collect::<String>();
        for n in 0..6 {
            std::fs::write(root.join(n.to_string()), &text).unwrap();
        }
        let mut screen = Screen {
            files: Files::scan(root),
            in_files: true,
            ..Screen::default()
        };
        screen.session.log.notice("Hello");
        screen.key(KeyCode::Enter.into(), 160, 13);
        let mut viewed = Vec::new();
        for _ in 0..6 {
            viewed.extend(
                screen
                    .frame(160, 13)
                    .rows
                    .into_iter()
                    .map(|line| line.right),
            );
            screen.key(KeyCode::PageDown.into(), 160, 13);
        }
        for line in text.lines() {
            assert!(
                viewed.iter().any(|row| row.text().ends_with(line)),
                "missing {line}"
            );
        }
    }

    fn split_at(cols: usize) -> usize {
        if cols >= 140 { cols - 38 } else { cols }
    }

    const WIDTHS: [usize; 7] = [80, 120, 121, 140, 159, 160, 200];

    /// The cells a terminal would show, so a misplaced wide character fails here.
    fn painted(frame: &Frame, cols: usize) -> Vec<String> {
        let row = |line: &Row| {
            let left = format!("{}{}", " ".repeat(line.x), line.left.text());
            assert!(width(&left) <= frame.split, "{cols}: {left}");
            if line.right.is_empty() {
                return left;
            }
            let gap = " ".repeat(frame.split - width(&left));
            let row = format!("{left}{gap}{}", line.right.text());
            assert!(width(&row) <= cols, "{cols}: {row}");
            row.trim_end().to_owned()
        };
        frame.rows.iter().map(row).collect()
    }

    fn changed_files(root: &std::path::Path) {
        let git = std::process::Command::new("git")
            .env_clear()
            .current_dir(root)
            .args(["init", "-q", "-b", "main"])
            .status();
        assert!(git.unwrap().success());
        std::fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
        std::fs::write(root.join("\u{ae00}.rs"), "// \u{d55c}\u{ae00}\n").unwrap();
    }

    #[test]
    fn every_supported_width_has_an_exact_layout() {
        let dir = tempfile::tempdir().unwrap();
        changed_files(dir.path());
        for cols in WIDTHS {
            let mut screen = Screen {
                files: Files::scan(dir.path()),
                folder: "/work".into(),
                ..Screen::default()
            };
            screen.session.name = "job".into();
            screen.session.model = Some("model".into());
            screen.session.tally.context = 42;
            screen.session.log.notice("\u{d55c}\u{ae00} e\u{301} 👩🏽‍💻");
            screen.editor.insert("\u{d55c}a");
            let panel = cols >= 140;
            let split = split_at(cols);
            let pad = |text: &str| format!("{text}{}", " ".repeat(split - width(text)));
            let field = " ".repeat(split - 7);
            let mut expected = [
                pad("  \u{d55c}\u{ae00} e\u{301} 👩🏽‍💻"),
                pad(""),
                pad(""),
                pad(""),
                format!("( \u{d55c}a{field} )"),
                pad("  /work (main) \u{b7} model default \u{b7} ctx 42    / commands"),
            ];
            if panel {
                let side = [
                    "\u{276f}  Changed files  up/down select",
                    "\u{2502}    ?? a.rs",
                    "\u{2502}  \u{276f} ?? \u{ae00}.rs",
                    "\u{2502}  -- \u{ae00}.rs --",
                    "\u{2502}  // \u{d55c}\u{ae00}",
                    "\u{2502}",
                ];
                for (row, side) in expected.iter_mut().zip(side) {
                    row.push_str(side);
                }
                for key in [KeyCode::Tab, KeyCode::Down, KeyCode::Enter] {
                    assert!(screen.key(key.into(), cols, 6).is_none());
                }
            }
            let frame = screen.frame(cols, 6);
            assert_eq!(
                painted(&frame, cols)
                    .iter()
                    .map(|row| row.trim_end())
                    .collect::<Vec<_>>(),
                expected
                    .iter()
                    .map(|row| row.trim_end())
                    .collect::<Vec<_>>(),
                "{cols}"
            );
            assert_eq!(frame.cursor, (!panel).then_some((5, 4)), "{cols}");
        }
    }

    #[test]
    fn the_board_stands_beside_every_conversation_and_lists_files_only_with_git() {
        let dir = tempfile::tempdir().unwrap();
        let mut screen = Screen {
            files: Files::scan(dir.path()),
            folder: "~".into(),
            ..ready()
        };
        screen.session.log.notice("word ".repeat(60));
        for key in [KeyCode::Tab, KeyCode::Down] {
            assert!(screen.key(key.into(), 200, 30).is_none());
            screen.frame(200, 30);
            assert!(!screen.in_files);
        }
        let board = shown(&mut screen, 200, 30);
        for text in ["Session", "Folder   ~", "Agents", "Main  idle"] {
            assert!(board.contains(text), "{text}: {board}");
        }
        for text in ["Branch", "Changes", "Git", "tab"] {
            assert!(!board.contains(text), "{text}: {board}");
        }
        assert!(!shown(&mut screen, 139, 30).contains("Agents"));
        // The files come with a repository, and focus leaves with them.
        changed_files(dir.path());
        screen.files.refresh(Files::scan(dir.path()));
        let board = shown(&mut screen, 200, 30);
        for text in ["Branch   main", "Changes  2 files", "?? a.rs", "tab review"] {
            assert!(board.contains(text), "{text}: {board}");
        }
        screen.key(KeyCode::Tab.into(), 200, 30);
        assert!(screen.in_files);
        assert!(shown(&mut screen, 200, 30).contains("Changed files"));
        screen.files.refresh(Files::default());
        assert!(shown(&mut screen, 200, 30).contains("Agents"));
        assert!(!screen.in_files);
    }

    fn tell(screen: &mut Screen, event: serde_json::Value) {
        let event = serde_json::from_value(event).unwrap();
        screen.session.receive(event).unwrap();
    }

    /// A run with two workers, one of them done.
    fn busy() -> Screen {
        use serde_json::json;
        let mut screen = ready();
        let ask = enter(&mut screen, "Map the crates").unwrap();
        for event in [
            json!({"type":"accepted","id":ask.id(),"run":"r","message":"1"}),
            json!({"type":"tool_started","seq":3,"run":"r","call":"a","tool":"delegate"}),
            json!({"type":"child_started","seq":3,"run":"r","call":"a","name":"mapper","task":"Map storage"}),
            json!({"type":"tool_started","seq":4,"run":"r","call":"b","tool":"delegate"}),
            json!({"type":"child_started","seq":4,"run":"r","call":"b","name":"tester","task":"Run tests"}),
            json!({"type":"child_activity","run":"r","call":"b","tool":"shell"}),
        ] {
            tell(&mut screen, event);
        }
        screen.session.now = std::time::Duration::from_secs(18);
        screen
    }

    #[test]
    fn a_worker_on_another_model_shows_which_one() {
        use serde_json::json;
        let mut screen = busy();
        assert!(!shown(&mut screen, 160, 40).contains("claude"));
        tell(
            &mut screen,
            json!({"type":"child_started","seq":7,"run":"r","call":"z","name":"critic","task":"Read it",
                "model":"claude-opus-5-6"}),
        );
        // Beside the name where it fits, and otherwise above the task.
        let wide = shown(&mut screen, 220, 40);
        let narrow = shown(&mut screen, 160, 40);
        assert!(
            wide.contains("critic \u{b7} claude-opus-5-6")
                || wide.contains("claude-opus-5-6 \u{b7} Read it"),
            "{wide}"
        );
        assert!(narrow.contains("claude-opus-5-6"), "{narrow}");
        assert!(narrow.contains("critic") && narrow.contains("mapper  Thinking"));
    }

    #[test]
    fn one_line_tells_what_a_run_does_and_leaves_with_the_answer() {
        use serde_json::json;
        let mut screen = busy();
        let wide = shown(&mut screen, 160, 40);
        for text in [
            "Working with 2 agents \u{b7} 18s",
            "Main  Waiting for agents",
            "mapper  Thinking",
            "Map storage",
            "tester  Running command",
            "agents 2",
            "ctrl+c stop",
            "Enter to steer \u{b7} /follow to queue",
        ] {
            assert!(wide.contains(text), "{text}: {wide}");
        }
        let narrow = shown(&mut screen, 90, 28);
        assert!(narrow.contains("mapper thinking   \u{25cf} tester running command"));
        tell(
            &mut screen,
            json!({"type":"child_ended","seq":5,"run":"r","call":"b","name":"tester","outcome":"failed"}),
        );
        assert!(shown(&mut screen, 90, 28).contains("Working with 1 agent \u{b7}"));
        assert!(shown(&mut screen, 160, 40).contains("\u{2715} tester \u{b7} failed"));
        // A tool that fails is the model's business. It is no news here.
        tell(
            &mut screen,
            json!({"type":"tool_ended","seq":6,"run":"r","call":"c","tool":"shell","outcome":"failed"}),
        );
        assert!(!shown(&mut screen, 90, 28).contains("shell"));
        tell(
            &mut screen,
            json!({"type":"done","seq":9,"run":"r","answer":"Mapped."}),
        );
        for (cols, height) in [(90, 28), (160, 40)] {
            let done = shown(&mut screen, cols, height);
            assert!(done.contains("Mapped.") && done.contains("/ commands"));
            assert!(!done.contains("18s \u{b7}") && !done.contains("Working with"));
        }
        assert!(!shown(&mut screen, 90, 28).contains("mapper"));
    }

    #[test]
    fn finished_workers_stay_on_the_board_until_newer_ones_replace_them() {
        use serde_json::json;
        let mut screen = busy();
        let id = |n: usize| format!("child-mapper-{n:032x}").replace("0000000000", "abcdef0123");
        for (call, name, outcome) in [("a", "mapper", "done"), ("b", "tester", "failed")] {
            tell(
                &mut screen,
                json!({"type":"child_ended","seq":5,"run":"r","call":call,"name":name,
                    "session":id(1),"outcome":outcome}),
            );
            // Two calls of one session leave a single row, for the last of them.
        }
        let board = shown(&mut screen, 160, 40);
        assert!(!board.contains("mapper"), "{board}");
        tell(
            &mut screen,
            json!({"type":"done","seq":9,"run":"r","answer":"Mapped."}),
        );
        let board = shown(&mut screen, 160, 40);
        assert!(board.contains("\u{25cb} Main  idle"), "{board}");
        assert!(
            board.contains("\u{2715} tester \u{b7} failed       abcdef 18s"),
            "{board}"
        );
        // The next run uses the same call names again.
        let ask = enter(&mut screen, "Again").unwrap();
        tell(
            &mut screen,
            json!({"type":"accepted","id":ask.id(),"run":"s","message":"2"}),
        );
        for n in 0..6 {
            let name = format!("w{n}");
            for event in [
                json!({"type":"child_started","seq":n,"run":"s","call":"b","name":name,"task":"Sort"}),
                json!({"type":"child_ended","seq":n,"run":"s","call":"b","name":name,
                    "session":format!("child-w-{n}{n}{n}{n}{n}{n}77"),"outcome":"done"}),
            ] {
                tell(&mut screen, event);
            }
        }
        tell(
            &mut screen,
            json!({"type":"child_started","seq":30,"run":"s","call":"b","name":"last","task":"Wait"}),
        );
        let board = shown(&mut screen, 160, 40);
        let at = |text: &str| {
            board
                .find(text)
                .unwrap_or_else(|| panic!("{text}: {board}"))
        };
        assert!(at("last  Thinking") < at("w5 \u{b7} done"));
        assert!(at("w5 \u{b7} done") < at("w1 \u{b7} done"));
        assert!(
            !board.contains("w0") && !board.contains("tester"),
            "{board}"
        );
        // Without the board, only this run's workers have a place.
        assert!(shown(&mut screen, 90, 28).contains("last thinking"));
    }

    #[test]
    fn one_free_row_parts_the_conversation_from_the_composer() {
        for (cols, height) in [(160, 40), (90, 28), (60, 12)] {
            let mut screen = ready();
            for n in 0..50 {
                screen.session.log.notice(format!("line {n}"));
            }
            screen.session.log.message(
                psys::protocol::Role::Assistant,
                "|A|B|\n|-|-|\n|1|2|".into(),
            );
            for text in ["", "one\ntwo"] {
                screen.editor.set(text);
                let frame = screen.frame(cols, height);
                let field = frame.rows.iter().rposition(|row| !row.left.tint);
                let field = frame.rows[..field.unwrap()]
                    .iter()
                    .rposition(|row| !row.left.tint)
                    .unwrap();
                assert!(frame.rows[field].left.is_empty(), "{cols}x{height}");
                assert!(!frame.rows[field - 1].left.is_empty(), "{cols}x{height}");
            }
            // Text that is scrolled back keeps the same edge.
            screen.session.log.scroll = 9;
            screen.editor.set("");
            let frame = screen.frame(cols, height);
            // Only the way back stands there.
            assert!(
                frame.rows[height - 3]
                    .left
                    .text()
                    .contains("Jump to latest")
            );
        }
    }

    const LEFT: MouseButton = MouseButton::Left;

    /// Hold the left button from one cell to another, and let go there.
    fn mark(screen: &mut Screen, from: (usize, usize), to: (usize, usize)) {
        screen.select(MouseEventKind::Down(LEFT), from.0, from.1);
        screen.select(MouseEventKind::Drag(LEFT), to.0, to.1);
        screen.select(MouseEventKind::Up(LEFT), to.0, to.1);
    }

    fn marked(frame: &Frame) -> Vec<String> {
        let rows = frame.rows.iter().map(|row| row.left.selected());
        rows.filter(|text| !text.is_empty()).collect()
    }

    fn row_of(frame: &Frame, text: &str) -> usize {
        let found = |row: &Row| row.left.text().contains(text);
        frame.rows.iter().position(found).unwrap()
    }

    #[test]
    fn letting_go_copies_wrapped_korean_text_as_it_was_written() {
        let mut screen = ready();
        let line = "\u{d55c}\u{ae00}\u{c740} \u{b450} \u{ce78}\u{c774}\u{b2e4} ".repeat(8);
        let line = line.trim_end();
        let text = format!("{line}\n\n- {line}\n- end");
        screen.session.log.message(Role::Assistant, text);
        for cols in [40, 41, 77] {
            let frame = screen.frame(cols, 30);
            let last = row_of(&frame, "- end");
            mark(&mut screen, (MARGIN, 0), (cols - 1, last));
            // The marks of a list stay, and no break of the layout does.
            let whole = format!("{line}\n\n- {line}\n- end");
            assert_eq!(screen.copies.take().as_deref(), Some(&*whole), "{cols}");
        }
        // Either cell of a wide letter takes the letter.
        let frame = screen.frame(77, 30);
        let first = row_of(&frame, "\u{d55c}");
        for (from, to) in [(2, 5), (3, 4), (5, 2)] {
            mark(&mut screen, (from, first), (to, first));
            assert_eq!(screen.copies.take().as_deref(), Some("\u{d55c}\u{ae00}"));
            assert_eq!(marked(&screen.frame(77, 30)), ["\u{d55c}\u{ae00}"]);
        }
    }

    #[test]
    fn a_makefile_keeps_its_tabs_when_it_is_copied_from_the_screen() {
        let mut screen = ready();
        let code = "```make\nall:\n\tgo build ./...\n\t\ttest -f \"a b\"\n```";
        screen.session.log.message(Role::Assistant, code.into());
        // While it streams it looks the same.
        screen.session.log.chunk("r", code);
        let frame = screen.frame(60, 30);
        let rows: Vec<_> = frame.rows.iter().map(|row| row.left.text()).collect();
        assert!(!rows.concat().contains("\\t"), "{rows:?}");
        let first = row_of(&frame, "all:");
        mark(&mut screen, (MARGIN, first), (59, first + 2));
        let copied = screen.copies.take().unwrap();
        assert_eq!(copied, "all:\n\tgo build ./...\n\t\ttest -f \"a b\"");
        // Each of its cells is the tab, and the letters stand behind all of them.
        mark(
            &mut screen,
            (MARGIN + 3, first + 1),
            (MARGIN + 5, first + 1),
        );
        assert_eq!(screen.copies.take().as_deref(), Some("\tgo"));
        let mut drawn = Vec::new();
        let frame = screen.frame(60, 30);
        frame.rows[first + 1].left.draw(None, &mut drawn).unwrap();
        let drawn = String::from_utf8(drawn).unwrap();
        assert!(drawn.contains("    ") && !drawn.contains('\t'), "{drawn:?}");
    }

    #[test]
    fn a_selection_stays_on_its_words_while_the_answer_grows_and_ends() {
        let mut screen = ready();
        screen.session.log.message(Role::User, "question".into());
        screen
            .session
            .log
            .chunk("r", "Take **three** ripe plums today.\n");
        let frame = screen.frame(60, 16);
        let row = row_of(&frame, "ripe");
        screen.select(MouseEventKind::Down(LEFT), MARGIN + 15, row);
        screen.select(MouseEventKind::Drag(LEFT), MARGIN + 24, row);
        assert_eq!(marked(&screen.frame(60, 16)), ["ripe plums"]);
        for n in 0..11 {
            screen.session.log.chunk("r", &format!("line {n}\n"));
            screen.frame(60, 16);
        }
        let frame = screen.frame(60, 16);
        assert_eq!(marked(&frame), ["ripe plums"]);
        assert!(row_of(&frame, "ripe") < row, "the text has moved up");
        // Laid out as Markdown, the same words stand elsewhere in the text.
        let whole = "Take **three** ripe plums today.\n\nDone.";
        screen.session.log.finish("r", Some(whole.into()));
        for cols in [60, 24, 60] {
            // A narrow row breaks inside the words.
            let all = marked(&screen.frame(cols, 16)).concat();
            assert_eq!(all, "ripe plums", "{cols}");
        }
        screen.select(MouseEventKind::Up(LEFT), 0, 0);
        assert_eq!(screen.copies.take().as_deref(), Some("ripe plums"));
        // An answer that says something else holds nothing of it.
        screen.session.log.chunk("s", "Seven pears");
        let row = row_of(&screen.frame(60, 16), "pears");
        mark(&mut screen, (MARGIN, row), (MARGIN + 4, row));
        screen
            .session
            .log
            .finish("s", Some("No fruit at all".into()));
        assert!(marked(&screen.frame(60, 16)).is_empty());
        // The same number of letters is not the same word. An emoji is one of them.
        for (raw, done, left) in [
            (
                "**go** \u{1f44d} apple",
                "**go** \u{1f44d} apple",
                "\u{1f44d} apple",
            ),
            ("**go** \u{1f44d} apple", "**go** \u{1f44d} grape", ""),
        ] {
            screen.session.log.chunk("t", raw);
            let row = row_of(&screen.frame(60, 16), "**go**");
            mark(&mut screen, (MARGIN + 7, row), (50, row));
            assert_eq!(marked(&screen.frame(60, 16)), ["\u{1f44d} apple"]);
            screen.session.log.finish("t", Some(done.into()));
            assert_eq!(marked(&screen.frame(60, 16)).concat(), left);
        }
    }

    #[test]
    fn a_link_that_shows_its_address_once_does_not_end_a_selection_behind_it() {
        let link = "[https://x.org](https://x.org)";
        let raw = format!("{link} target one {link} target two");
        // Forwards, backwards, and the second of two equal words.
        for (from, to, left) in [
            ((31, 0), (36, 0), "target"),
            ((40, 0), (31, 0), "target one"),
            ((73, 0), (78, 0), "target"),
        ] {
            let mut screen = ready();
            screen.session.log.chunk("r", &raw);
            let row = row_of(&screen.frame(120, 16), "target");
            mark(&mut screen, (MARGIN + from.0, row), (MARGIN + to.0, row));
            assert_eq!(screen.copies.take().as_deref(), Some(left));
            screen.session.log.finish("r", Some(raw.clone()));
            let frame = screen.frame(120, 16);
            assert_eq!(marked(&frame), [left]);
            assert_eq!(screen.session.log.selected().as_deref(), Some(left));
            let text = frame.rows[row].left.text().to_owned();
            assert_eq!(text, "https://x.org target one https://x.org target two");
            // The stretch goes on from the same place.
            screen.session.log.stretch(row, MARGIN + text.len(), MARGIN);
            let on = screen.session.log.selected().unwrap();
            assert!(on.ends_with("two") || from.0 == 40, "{on}");
        }
    }

    #[test]
    fn signs_stay_selected_when_the_marks_around_them_go() {
        let link = "[https://x.org](https://x.org)";
        for (raw, chosen) in [
            ("**bold** a != b".to_owned(), "!="),
            ("**bold** a != b".to_owned(), "a !="),
            ("**bold** *a* != **b**!".to_owned(), "!="),
            ("**so** (see `x`), \"yes\".".to_owned(), "\"yes\"."),
            (format!("{link} a += b, c += d."), "+= d."),
            (format!("{link} a += b, c += d."), "+= b,"),
            (format!("{link} ... end"), "..."),
        ] {
            for backwards in [false, true] {
                let mut screen = ready();
                screen.session.log.chunk("r", &raw);
                let row = row_of(&screen.frame(120, 16), &raw);
                let from = MARGIN + raw.rfind(chosen).unwrap();
                let (mut from, mut to) = (from, from + chosen.len() - 1);
                if backwards {
                    (from, to) = (to, from);
                }
                mark(&mut screen, (from, row), (to, row));
                assert_eq!(screen.copies.take().as_deref(), Some(chosen));
                screen.session.log.finish("r", Some(raw.clone()));
                let frame = screen.frame(120, 16);
                assert_eq!(marked(&frame), [chosen], "{raw} {backwards}");
                assert_eq!(screen.session.log.selected().as_deref(), Some(chosen));
                assert!(!frame.rows[row].left.text().contains("**"));
            }
        }
    }

    #[test]
    fn a_click_selects_nothing_and_an_edge_scrolls_while_the_button_is_held() {
        let mut screen = ready();
        for n in 0..60 {
            screen.session.log.notice(format!("row {n}"));
        }
        let frame = screen.frame(80, 20);
        let top = frame.rows[0].left.text().to_owned();
        mark(&mut screen, (4, 5), (4, 5));
        assert!(screen.copies.is_none() && marked(&screen.frame(80, 20)).is_empty());

        screen.select(MouseEventKind::Down(LEFT), 2, 3);
        screen.select(MouseEventKind::Drag(LEFT), 2, 0);
        for step in 1..=10 {
            screen.session.now = CREEP * step;
            assert!(screen.tick(), "{step}");
            assert!(!screen.tick(), "one row at a time");
            screen.frame(80, 20);
        }
        assert_eq!(screen.session.log.scroll, 10);
        // Everything between the cell that was pressed and the top is selected.
        assert_eq!(marked(&screen.frame(80, 20)).len(), 14);
        // Below the conversation it goes back down and stops at the end.
        screen.select(MouseEventKind::Drag(LEFT), 2, 19);
        for step in 11..40 {
            screen.session.now = CREEP * step;
            screen.tick();
            screen.frame(80, 20);
        }
        assert_eq!(screen.session.log.scroll, 0);
        screen.select(MouseEventKind::Up(LEFT), 2, 19);
        let copied = screen.copies.take().unwrap();
        assert!(
            copied.ends_with("row 58\nr") || copied.ends_with("row 59"),
            "{copied}"
        );
        assert!(!copied.contains(&*top));
        // The wheel moves the far end too.
        screen.select(MouseEventKind::Down(LEFT), 2, 6);
        screen.select(MouseEventKind::Drag(LEFT), 2, 5);
        screen.wheel(2, 5, true);
        assert_eq!(marked(&screen.frame(80, 20)).len(), 2 + NOTCH);
    }

    #[test]
    fn ctrl_c_copies_a_selection_before_it_stops_anything() {
        let mut screen = ready();
        screen
            .session
            .log
            .message(Role::Assistant, "plum jam".into());
        screen.session.run = Some("r".into());
        let row = row_of(&screen.frame(100, 24), "plum");
        mark(&mut screen, (2, row), (5, row));
        assert_eq!(screen.copies.take().as_deref(), Some("plum"));
        let command = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::SUPER);
        assert!(screen.key(command, 100, 24).is_none());
        assert_eq!(screen.copies.take().as_deref(), Some("plum"));
        assert!(screen.interrupt().is_none());
        assert_eq!(screen.copies.take().as_deref(), Some("plum"));
        // The next one stops the work.
        assert!(matches!(screen.interrupt(), Some(Request::Stop { .. })));
        assert!(screen.copies.is_none());

        // What is selected in the composer is copied too, and stays there.
        let mut screen = ready();
        screen.editor.set("ripe");
        let all = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::SUPER);
        screen.key(all, 100, 24);
        assert!(screen.interrupt().is_none());
        assert_eq!(screen.copies.take().as_deref(), Some("ripe"));
        assert_eq!(screen.editor.text(), "ripe");
        screen.interrupt();
        assert!(screen.editor.text().is_empty());
        // Typing lets go of a selection, so a later Ctrl+C means what it says.
        screen.session.log.message(Role::Assistant, "pear".into());
        let row = row_of(&screen.frame(100, 24), "pear");
        mark(&mut screen, (2, row), (5, row));
        typed(&mut screen, "x");
        assert!(marked(&screen.frame(100, 24)).is_empty());
    }

    #[test]
    fn the_status_says_only_what_is_known_about_a_copy() {
        let mut screen = ready();
        let say = |screen: &mut Screen, copied| {
            screen.finished(Finished::Copied(copied));
            screen.status(120).0.text().to_owned()
        };
        let done = say(&mut screen, Copied::Done { characters: 12 });
        assert!(done.ends_with("Copied 12 characters"), "{done}");
        let asked = say(&mut screen, Copied::Ask("plum".into()));
        assert!(asked.ends_with("Asked the terminal to copy"), "{asked}");
        let failed = say(&mut screen, Copied::Failed("pbcopy: exit status: 1".into()));
        assert!(failed.ends_with("Not copied (pbcopy: exit status: 1)"));
        screen.session.now = SAID;
        assert!(screen.tick());
        assert!(screen.status(120).0.text().ends_with("/ commands"));
    }

    #[test]
    fn slash_copy_takes_the_last_answer_or_its_code_as_written() {
        let mut screen = ready();
        enter(&mut screen, "/copy ");
        assert!(screen.copies.is_none());
        assert!(shown(&mut screen, 100, 24).contains("no answer to copy"));
        let first = "Run **this**:\n\n- one\n  ```sh\n  ls -a\n  pwd\n  ```\n\n```\nlast  one\n```";
        screen.session.log.message(Role::Assistant, first.into());
        screen.session.log.message(Role::User, "more".into());
        enter(&mut screen, "/copy code");
        assert_eq!(screen.copies.take().as_deref(), Some("last  one"));
        enter(&mut screen, "/copy ");
        assert_eq!(screen.copies.take().as_deref(), Some(first));
        screen
            .session
            .log
            .message(Role::Assistant, "*No* code".into());
        enter(&mut screen, "/copy code");
        assert_eq!(screen.copies.take().as_deref(), Some("last  one"));
        // Inside a message it takes only its own name out.
        typed(&mut screen, "see /copy");
        press(&mut screen, KeyCode::Down);
        press(&mut screen, KeyCode::Enter);
        assert_eq!(screen.copies.take().as_deref(), Some("*No* code"));
        assert_eq!(screen.editor.text(), "see ");
    }

    #[test]
    fn the_way_back_counts_new_messages_and_leads_to_the_latest() {
        let mut screen = ready();
        for n in 0..60 {
            screen.session.log.notice(format!("row {n}"));
        }
        assert!(!shown(&mut screen, 80, 20).contains("latest"));
        for by_key in [true, false] {
            screen.wheel(3, 3, true);
            let still = shown(&mut screen, 80, 20);
            assert!(still.contains("\u{2193} Jump to latest") && !still.contains("new"));
            // One answer counts once, however many pieces it comes in.
            screen.session.log.chunk("r", "Ripe ");
            screen.session.log.chunk("r", "plums");
            screen.session.log.finish("r", Some("Ripe plums".into()));
            assert!(shown(&mut screen, 80, 20).contains("latest \u{b7} 1 new message\n"));
            screen.session.log.failure("no jars");
            let frame = screen.frame(80, 20);
            let row = row_of(&frame, "latest \u{b7} 2 new messages");
            if by_key {
                // In a text, End goes to the end of the line.
                screen.editor.set("x");
                press(&mut screen, KeyCode::End);
                assert_ne!(screen.session.log.scroll, 0);
                screen.editor.set("");
                press(&mut screen, KeyCode::End);
            } else {
                screen.click(1, row);
                assert_ne!(screen.session.log.scroll, 0);
                screen.click(frame.rows[row].x + 2, row);
            }
            let end = shown(&mut screen, 80, 20);
            assert!(end.contains("no jars") && !end.contains("latest"));
        }
    }

    #[test]
    fn an_answer_that_was_cut_off_says_so_below_its_words() {
        use serde_json::json;
        for end in [
            json!({"type":"stopped","seq":3,"run":"r"}),
            json!({"type":"error","id":null,"run":"r","code":"model_unavailable","cause":"Away"}),
        ] {
            let mut screen = ready();
            screen.session.run = Some("r".into());
            tell(
                &mut screen,
                json!({"type":"text","run":"r","text":"Nobody asked"}),
            );
            // A new try starts over, and what the last one said is gone.
            let again = json!({"type":"retrying","run":"r","after_ms":1,"reason":"busy"});
            tell(&mut screen, again);
            assert!(!shown(&mut screen, 90, 24).contains("Nobody"));
            tell(
                &mut screen,
                json!({"type":"text","run":"r","text":"Three **pl"}),
            );
            let live = shown(&mut screen, 90, 24);
            assert!(live.contains("Three **pl") && !live.contains("[interrupted]"));
            tell(&mut screen, end);
            let frame = screen.frame(90, 24);
            let row = row_of(&frame, "Three **pl");
            assert_eq!(frame.rows[row + 1].left, "[interrupted]");
            assert_eq!(screen.session.log.last_answer(), Some("Three **pl"));
        }
        // Nothing was said, so nothing was cut off.
        let mut screen = ready();
        screen.session.run = Some("r".into());
        tell(&mut screen, json!({"type":"stopped","seq":3,"run":"r"}));
        assert!(!shown(&mut screen, 90, 24).contains("[interrupted]"));
    }

    #[test]
    fn the_board_names_the_conversation_and_leaves_tokens_to_the_status() {
        use serde_json::json;
        let mut screen = busy();
        screen.session.tally.read = 500;
        screen.session.tally.output = 20;
        assert!(!shown(&mut screen, 160, 40).contains("Title"));
        let title = "Mend the \u{b2e4}\u{b9ac} that leads to the harbour lights";
        tell(&mut screen, json!({"type":"session_title","title":title}));
        let rows = painted(&screen.frame(160, 40), 160);
        let board = |row: &String| row.chars().skip(100).collect::<String>();
        let at = |text: &str| rows.iter().position(|row| board(row).contains(text));
        assert_eq!(at("Title"), at("Session").map(|row| row + 1));
        assert!(at("Title") < at("Folder") && at("Mode") < at("ID"));
        assert!(rows.iter().any(|row| row.contains("harbour lights")));
        assert_eq!(at("Tokens"), None);
        assert!(rows.last().unwrap().contains("in 500 / out 20"));
        tell(&mut screen, json!({"type":"session_title","title":""}));
        assert!(!shown(&mut screen, 160, 40).contains("Title"));
    }

    #[test]
    fn dragging_the_divider_changes_the_width_of_the_board_within_its_limits() {
        let mut screen = busy();
        // By default the conversation has everything the board does not need.
        for (cols, split) in [(140, 102), (160, 122), (240, 202)] {
            assert_eq!(screen.frame(cols, 20).split, split);
        }
        let ink = |frame: &Frame| frame.rows[3].right.ink_at_start();
        let mut frame = screen.frame(160, 20);
        assert_eq!(ink(&frame), Some(Ink::Muted));
        // Pressing anywhere else selects nothing and moves nothing.
        for (column, row) in [(119, 3), (124, 3), (10, 3)] {
            assert!(!screen.drag(MouseEventKind::Down(LEFT), column, row));
            assert!(!screen.drag(MouseEventKind::Drag(LEFT), 100, 3));
        }
        assert_eq!(screen.frame(160, 20).split, 122);
        for (from, to, split) in [
            // Wider, narrower, then past both limits.
            (122, 100, 100),
            (101, 120, 120),
            (119, 158, 134),
            (134, 3, 80),
        ] {
            assert!(screen.drag(MouseEventKind::Down(LEFT), from, 3));
            assert!(screen.drag(MouseEventKind::Drag(LEFT), to, 4));
            frame = screen.frame(160, 20);
            assert_eq!(frame.split, split);
            assert_eq!(ink(&frame), Some(Ink::Accent));
            painted(&frame, 160);
            assert!(screen.drag(MouseEventKind::Up(LEFT), to, 4));
            assert!(!screen.drag(MouseEventKind::Drag(LEFT), 90, 4));
            frame = screen.frame(160, 20);
            assert_eq!((frame.split, ink(&frame)), (split, Some(Ink::Muted)));
        }
        // A smaller window narrows it for now, and a narrow one folds it away.
        assert_eq!(screen.frame(140, 20).split, 70);
        assert_eq!(screen.frame(120, 20).split, 120);
        assert!(!screen.drag(MouseEventKind::Down(LEFT), 120, 3));
        assert_eq!(screen.frame(160, 20).split, 80);
    }

    #[test]
    fn a_failing_engine_is_told_once_and_stays_on_the_board() {
        use serde_json::json;
        let mut screen = ready();
        screen.debug = true;
        for n in 2..5 {
            tell(
                &mut screen,
                json!({"type":"debug","id":90,
                    "advisory":format!("Atropos has failed {n} times in a row (model busy).")}),
            );
        }
        let wide = shown(&mut screen, 160, 40);
        assert_eq!(wide.matches("Atropos has failed").count(), 2, "{wide}");
        assert!(wide.contains("failed 2 times") && wide.contains("failed 4 times"));
        tell(&mut screen, json!({"type":"debug","id":91}));
        let well = shown(&mut screen, 160, 40);
        assert_eq!(well.matches("Atropos has failed").count(), 1, "{well}");
    }

    #[test]
    fn the_status_line_names_the_work_and_keeps_its_place_while_the_model_thinks() {
        use serde_json::json;
        let mut screen = ready();
        let ask = enter(&mut screen, "Fix the page").unwrap();
        let command = "node --test --test-reporter=spec test/renderer/\u{2026}";
        for event in [
            json!({"type":"accepted","id":ask.id(),"run":"r","message":"1"}),
            json!({"type":"progress","seq":3,"run":"r","text":"Running the tests first."}),
            json!({"type":"tool_started","seq":3,"run":"r","call":"a","tool":"shell","about":command}),
        ] {
            tell(&mut screen, event);
        }
        screen.session.now = std::time::Duration::from_secs(252);
        let running = format!("\u{25cf} Running: {command} \u{b7} 4m 12s");
        let wide = shown(&mut screen, 100, 28);
        assert!(wide.contains("\u{203a} Running the tests first."), "{wide}");
        assert!(wide.contains(&running), "{wide}");
        // The time stays when the command does not fit.
        let live = screen.live(40).unwrap();
        assert!(live.width() <= 40 && live.text().ends_with("\u{b7} 4m 12s"));
        assert!(live.text().contains("Running: node --test"));
        tell(
            &mut screen,
            json!({"type":"tool_ended","seq":4,"run":"r","call":"a","tool":"shell","outcome":"done"}),
        );
        screen.session.now += std::time::Duration::from_secs(18);
        let live = screen.live(120).unwrap();
        assert_eq!(
            live.text(),
            format!("\u{25cf} Thinking \u{b7} step 1 \u{b7} last: ran {command} \u{b7} 4m 30s")
        );
        for event in [
            json!({"type":"tool_started","seq":5,"run":"r","call":"b","tool":"work_list","about":"2/4 Verifying in browser"}),
            json!({"type":"tool_ended","seq":6,"run":"r","call":"b","tool":"work_list","outcome":"done"}),
        ] {
            tell(&mut screen, event);
        }
        screen.session.now += std::time::Duration::from_secs(10);
        let shown = shown(&mut screen, 100, 28);
        assert!(shown.contains("Thinking \u{b7} 2/4 Verifying in browser \u{b7} 4m 40s"));
        assert!(
            !shown.contains("shell") && !shown.contains("work_list"),
            "{shown}"
        );
    }

    #[test]
    fn the_whole_list_stands_with_its_evidence_until_nothing_is_open() {
        use serde_json::json;
        let mut screen = busy();
        let started = |call: &str, list: serde_json::Value| json!({"type":"tool_started","seq":5,"run":"r","call":call,"tool":"work_list","list":list});
        let ended = |call: &str, outcome: &str| json!({"type":"tool_ended","seq":6,"run":"r","call":call,"tool":"work_list","outcome":outcome});
        let part = |n: usize, done: bool| json!({"text":format!("Part {n}"),"done":done,"evidence":format!("check {n}")});
        let (first, second) = (
            "\u{2713} Part 1 \u{b7} check 1",
            "\u{25cb} Part 2 \u{b7} check 2",
        );
        tell(
            &mut screen,
            started("l", json!([part(1, true), part(2, false)])),
        );
        assert!(!shown(&mut screen, 100, 28).contains("Part"));
        tell(&mut screen, ended("l", "done"));
        // A refused list changes nothing.
        tell(&mut screen, started("m", json!([part(9, false)])));
        tell(&mut screen, ended("m", "failed"));
        for (cols, height) in [(100, 28), (160, 40)] {
            let page = shown(&mut screen, cols, height);
            assert!(page.contains(first) && page.contains(second), "{page}");
            assert!(!page.contains("Part 9"), "{page}");
        }
        // An open item outlives the run, as it does for the model.
        tell(
            &mut screen,
            json!({"type":"done","seq":7,"run":"r","answer":"Which one?"}),
        );
        assert!(shown(&mut screen, 100, 28).contains(second));

        // Reopened, the list comes with the history. A long one starts near
        // its first open item.
        let mut screen = Screen::default();
        tell(
            &mut screen,
            json!({"type":"ready","version":1,"session":"old","resumed":true}),
        );
        let long: Vec<_> = (1..=12).map(|n| part(n, n < 6)).collect();
        tell(
            &mut screen,
            json!({"type":"history","id":1,"messages":[{"role":"user","seq":2,"text":"Go"}],"list":long}),
        );
        let page = shown(&mut screen, 100, 40);
        assert!(!page.contains("Part 4"), "{page}");
        for text in [
            "\u{2713} Part 5 \u{b7} check 5",
            "\u{25cb} Part 6 \u{b7} check 6",
            "  +6 more",
        ] {
            assert!(page.contains(text), "{text}: {page}");
        }
    }

    #[test]
    fn enter_steers_and_follow_waits_in_the_tray_until_its_turn() {
        use serde_json::json;
        let mut screen = busy();
        let steer = enter(&mut screen, "Skip the tests").unwrap();
        assert!(matches!(
            &steer,
            Request::Words {
                when: When::Interrupt,
                ..
            }
        ));
        tell(
            &mut screen,
            json!({"type":"accepted","id":steer.id(),"run":"r","message":"7"}),
        );
        assert!(shown(&mut screen, 90, 28).contains("steer  Skip the tests   steering\u{2026}"));
        for (n, text) in ["Then sum up", "Then push", "Then rest", "Then wake"]
            .into_iter()
            .enumerate()
        {
            let follow = enter(&mut screen, &format!("/follow {text}")).unwrap();
            assert!(matches!(
                &follow,
                Request::Words {
                    when: When::Follow,
                    ..
                }
            ));
            tell(
                &mut screen,
                json!({"type":"accepted","id":follow.id(),"run":"r","message":(8 + n).to_string()}),
            );
        }
        let tray = shown(&mut screen, 90, 28);
        assert!(tray.contains("Queued: Then sum up") && tray.contains("Then rest  +1 more"));
        assert!(!tray.contains("( Then"));
        tell(
            &mut screen,
            json!({"type":"placed","seq":20,"run":"r","message":"7"}),
        );
        tell(
            &mut screen,
            json!({"type":"text","run":"r","text":"First answer"}),
        );
        tell(
            &mut screen,
            json!({"type":"placed","seq":30,"run":"r","message":"8"}),
        );
        tell(
            &mut screen,
            json!({"type":"text","run":"r","text":"Second"}),
        );
        let after = shown(&mut screen, 90, 28);
        assert!(!after.contains("steering"));
        let at = |text: &str| {
            after
                .find(text)
                .unwrap_or_else(|| panic!("{text}: {after}"))
        };
        assert!(at("Skip the tests") < at("First answer"));
        assert!(at("First answer") < at("( Then sum up"));
        assert!(at("( Then sum up") < at("Second"));
        assert!(at("Second") < at("Queued: Then push"));
        // What the run never read is said, not lost.
        tell(&mut screen, json!({"type":"stopped","seq":40,"run":"r"}));
        let stopped = shown(&mut screen, 90, 28);
        assert!(stopped.contains("Not sent, the work ended first: Then push"));
        assert!(!stopped.contains("Queued:"));
    }

    #[test]
    fn debug_shows_three_engines_and_gives_way_in_a_short_window() {
        use serde_json::json;
        let mut screen = busy();
        for text in ["/debug on", "/debug"] {
            assert!(enter(&mut screen, text).is_none());
        }
        assert!(!screen.debug);
        assert!(screen.session.upkeep(false).is_none());
        enter(&mut screen, "/debug");
        let look = screen.session.upkeep(true).unwrap();
        assert!(matches!(look, Request::Debug { .. }));
        // One look at a time, and only every few seconds.
        assert!(screen.session.upkeep(true).is_none());
        tell(
            &mut screen,
            json!({"type":"debug","id":look.id(),
                "moirai":{"state":"running","model":"plum-mini","done":3,"pending":1,
                    "latest":{"model":"plum-mini","step":"form","ended_ms":5,"input":12345,"output":340}},
                "pieria":{"rules":2,"proposed":1,"correction":"Use commas","initiative":"open",
                    "model":"fig-judge",
                    "latest":{"model":"fig-judge","step":"judgment","ended_ms":6,"input":2100,"output":17}}}),
        );
        assert!(screen.session.upkeep(true).is_none());
        let wide = shown(&mut screen, 160, 40);
        for text in [
            "Engines",
            "running",
            "3 done, 1 pending",
            "form, 12.3k in, 340 out",
            "Lachesis active \u{b7} 2 rules",
            "corrections  1 to approve",
            "check-ins    open",
            "last  Use commas",
            "fig-judge",
            "judgment, 2.1k in, 17 out",
        ] {
            assert!(wide.contains(text), "{text}: {wide}");
        }
        for name in ["Icarus", "Larnax", "RIYA", "Cradle", "Moirai", "Pieria"] {
            assert!(!wide.contains(name));
        }
        // An engine that is off keeps its row.
        let row = wide.lines().find(|line| line.contains("Clotho"));
        assert!(row.is_some_and(|row| row.contains("off")), "{wide}");
        assert!(shown(&mut screen, 90, 28).contains("Atropos  \u{25cf} running \u{b7} 3 done"));
        let short = shown(&mut screen, 90, 8);
        assert!(short.contains("Working with 2 agents") && !short.contains("Atropos"));
        enter(&mut screen, "/debug off");
        assert!(!shown(&mut screen, 160, 40).contains("Atropos"));
        assert!(!shown(&mut screen, 90, 28).contains("Atropos"));
        // A core that cannot answer is asked again later, without a message.
        screen.session.now += std::time::Duration::from_secs(3);
        let look = screen.session.upkeep(true).unwrap();
        tell(
            &mut screen,
            json!({"type":"error","id":look.id(),"run":null,"code":"invalid","cause":"Unknown"}),
        );
        assert!(!shown(&mut screen, 90, 28).contains("Unknown"));
        screen.session.now += std::time::Duration::from_secs(3);
        assert!(screen.session.upkeep(true).is_some());
    }

    #[test]
    fn the_wheel_moves_only_what_is_under_the_pointer() {
        let mut screen = busy();
        for n in 0..60 {
            screen.session.log.notice(format!("line {n}"));
        }
        let height = 12;
        screen.frame(160, height);
        screen.wheel(5, 2, true);
        assert_eq!((screen.session.log.scroll, screen.board_scroll), (3, 0));
        screen.wheel(130, 2, false);
        assert_eq!((screen.session.log.scroll, screen.board_scroll), (3, 3));
        // The end of the board is the end.
        for _ in 0..20 {
            screen.wheel(130, 11, false);
            screen.frame(160, height);
        }
        assert!(screen.board_scroll < 10);
        assert!(shown(&mut screen, 160, height).contains("Run tests"));
        // The composer and the status have nothing to scroll.
        for row in [10, 11] {
            screen.wheel(5, row, true);
        }
        assert_eq!(screen.session.log.scroll, 3);
        screen.wheel(5, 2, false);
        screen.wheel(5, 2, false);
        assert_eq!(screen.session.log.scroll, 0);
    }

    #[test]
    fn the_wheel_reads_a_question_without_answering_it() {
        let mut screen = reviewing();
        let shown_at = |screen: &mut Screen| painted(&screen.frame(60, 12), 60);
        shown_at(&mut screen);
        for up in [false, false, true] {
            screen.wheel(5, 11, up);
            shown_at(&mut screen);
        }
        assert!(screen.session.question().is_some());
    }

    #[test]
    fn long_mixed_text_stays_inside_the_conversation_at_every_width() {
        let dir = tempfile::tempdir().unwrap();
        changed_files(dir.path());
        let words = "\u{d55c}\u{ae00}e\u{301}👩🏽‍💻 plain ".repeat(40);
        let answer = format!("{words}\n\n|\u{d55c}|B|\n|-|-|\n|{words}|x|\n\n```\n{words}\n```");
        for cols in WIDTHS.into_iter().chain([10, 20, 38, 60]) {
            for height in [3, 5, 14, 24, 60] {
                let mut screen = Screen {
                    files: Files::scan(dir.path()),
                    folder: "/\u{d55c}\u{ae00}".repeat(60),
                    ..Screen::default()
                };
                screen.session.name = "job".into();
                painted(&screen.frame(cols, height), cols);
                screen
                    .session
                    .log
                    .message(psys::protocol::Role::Assistant, answer.clone());
                screen.editor.insert(&words);
                let frame = screen.frame(cols, height);
                let rows = painted(&frame, cols);
                let text = rows.join("\n").to_lowercase();
                assert!(!text.contains("localix"));
                assert!(!text.replace('\n', "").contains(char::is_control));
                assert_eq!(frame.split, split_at(cols));
                let (x, y) = frame.cursor.unwrap();
                assert!(frame.rows[y].left.tint && x < frame.split - 2);
                for line in frame.rows.iter().filter(|line| line.left.tint) {
                    assert_eq!(line.left.width(), frame.split, "{cols}x{height}");
                }
            }
        }
    }

    #[test]
    fn the_status_keeps_its_hint_and_badges_when_space_is_short() {
        let mut screen = Screen {
            folder: "/a/long/project/path".repeat(4),
            ..ready()
        };
        screen.session.planning = true;
        screen.session.model = Some("provider/a-long-model-name".into());
        screen.session.effort = Some("high".into());
        screen.session.window = Some(200_000);
        screen.session.tally.context = 16_000;
        screen.session.tally.read = 86;
        screen.session.tally.plain = 14;
        for cols in 24..=200 {
            let idle = screen.status(cols).0;
            assert!(
                idle.text().ends_with("PLAN    / commands"),
                "{cols}: {idle:?}"
            );
            assert!(idle.width() <= cols);
            screen.session.run = Some("r".into());
            assert!(
                screen
                    .status(cols)
                    .0
                    .text()
                    .ends_with("PLAN    ctrl+c stop")
            );
            screen.session.stopping = Some(1);
            assert!(screen.status(cols).0.text().ends_with("Stopping..."));
            screen.session.run = None;
            screen.session.stopping = None;
        }
        screen.session.planning = false;
        screen.folder = "~/dev/psyche".into();
        assert_eq!(
            screen.status(120).0.text(),
            "~/dev/psyche \u{b7} provider/a-long-model-name high \u{b7} ctx 8% \u{b7} cache 86% \u{b7} in 100 / out 0    / commands"
        );
        screen.session.tally.output = 1200;
        screen.session.tally.cost = Some(Cost {
            nanos: 138_000_000,
            estimated: true,
            partial: false,
        });
        // The last part goes first when space is short.
        let parts = ["ctx 8%", "cache 86%", "in 100 / out 1.2k", "~$0.14"];
        let wide = screen.status(140).0;
        assert!(wide.text().contains(&parts.join(" \u{b7} ")), "{wide:?}");
        for cols in 60..140 {
            let line = screen.status(cols).0;
            let held = parts.map(|part| line.text().contains(part));
            assert!(held.is_sorted_by(|a, b| a >= b), "{cols}: {line:?}");
        }
        let narrow = screen.status(60).0;
        assert!(
            narrow
                .text()
                .contains("~/dev/psyche \u{b7} provider/a-long")
        );
        assert!(!narrow.text().contains("cache"));
    }

    /// A screen whose core has greeted it.
    fn ready() -> Screen {
        let mut screen = Screen::default();
        screen.session.name = "current".into();
        screen
    }

    fn press(screen: &mut Screen, code: KeyCode) -> Option<Request> {
        screen.key(code.into(), 100, 24)
    }

    fn typed(screen: &mut Screen, text: &str) -> Option<Request> {
        text.chars()
            .filter_map(|c| press(screen, KeyCode::Char(c)))
            .last()
    }

    fn enter(screen: &mut Screen, text: &str) -> Option<Request> {
        screen.editor.set(text);
        press(screen, KeyCode::Enter)
    }

    fn shown(screen: &mut Screen, cols: usize, height: usize) -> String {
        painted(&screen.frame(cols, height), cols).join("\n")
    }

    #[test]
    fn lines_entered_while_opening_go_out_in_order_once_it_is_open() {
        use serde_json::json;
        let mut screen = Screen::default();
        assert!(enter(&mut screen, "First").is_none());
        assert!(enter(&mut screen, "/model plum").is_none());
        assert!(screen.editor.text().is_empty());
        assert!(shown(&mut screen, 100, 24).contains("Queued: First"));
        assert!(screen.release().is_none());

        let hello = json!({"type":"ready","version":1,"session":"s","resumed":true});
        let hello = serde_json::from_value(hello).unwrap();
        let asked = screen.session.receive(hello).unwrap().unwrap();
        // The earlier messages come first.
        assert!(enter(&mut screen, "Third").is_none() && screen.release().is_none());
        tell(
            &mut screen,
            json!({"type":"history","id":asked.id(),"messages":[],"list":[]}),
        );
        // Whether a run goes on is not known yet.
        assert!(screen.release().is_none());
        let status = screen.session.upkeep(false).unwrap();
        tell(
            &mut screen,
            json!({"type":"status","id":status.id(),"run":null}),
        );
        let sent = screen.release().unwrap();
        assert!(matches!(&sent, Request::Prompt { text, .. } if text == "First"));
        assert!(screen.release().is_none());
        tell(
            &mut screen,
            json!({"type":"accepted","id":sent.id(),"run":"r","message":"1"}),
        );
        // A line that is refused returns to the composer with its reason.
        screen.editor.set("rest");
        assert!(screen.release().is_none());
        assert_eq!(screen.editor.text(), "/model plum\nrest");
        assert!(shown(&mut screen, 100, 24).contains("wait for the run to finish"));
        assert!(
            matches!(screen.release(), Some(Request::Words { text, when: When::Follow, .. })
            if text == "Third")
        );
    }

    #[test]
    fn an_early_line_does_not_redirect_work_that_already_goes_on() {
        use serde_json::json;
        let mut screen = Screen::default();
        enter(&mut screen, "And the pears");
        let ready = json!({"type":"ready","version":1,"session":"s","resumed":false});
        tell(&mut screen, ready);
        let status = screen.session.upkeep(false).unwrap();
        assert!(screen.release().is_none());
        tell(
            &mut screen,
            json!({"type":"status","id":status.id(),"run":"r"}),
        );
        assert!(matches!(screen.release(),
            Some(Request::Words { run, when: When::Follow, .. }) if run == "r"));
    }

    #[test]
    fn a_conversation_that_never_opens_gives_its_lines_back() {
        let mut screen = Screen::default();
        enter(&mut screen, "First");
        enter(&mut screen, "Second");
        screen.editor.set("rest");
        assert_eq!(screen.draft().text(), "First\nSecond\nrest");
    }

    #[test]
    fn the_menu_filters_moves_completes_and_hides_without_losing_text() {
        let mut screen = ready();
        typed(&mut screen, "/");
        let menu = shown(&mut screen, 100, 24);
        assert!(menu.contains("\u{276f} /dw"));
        for name in ["/du", "/dg", "/dc", "/new", "/resume", "/model", "/help"] {
            assert!(menu.contains(name), "{name}");
        }
        typed(&mut screen, "e");
        let frame = screen.frame(100, 24);
        let row = |name: &str| {
            let row = frame.rows.iter().find(|r| r.left.text().contains(name));
            row.unwrap().left.clone()
        };
        assert!(row("/effort").tint && row("/effort").text().starts_with("\u{276f}"));
        assert!(!row("/exit").tint);
        press(&mut screen, KeyCode::Down);
        assert!(shown(&mut screen, 100, 24).contains("\u{276f} /exit"));
        // The selection wraps, and both pairs of keys move it.
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        screen.key(ctrl('n'), 100, 24);
        assert!(shown(&mut screen, 100, 24).contains("\u{276f} /effort"));
        screen.key(ctrl('n'), 100, 24);
        screen.key(ctrl('p'), 100, 24);
        press(&mut screen, KeyCode::Tab);
        assert_eq!(screen.editor.text(), "/effort ");
        // Nothing is chosen yet, so Enter opens the sheet.
        assert!(!shown(&mut screen, 100, 24).contains('\u{276f}'));
        assert!(press(&mut screen, KeyCode::Enter).is_none());
        assert!(shown(&mut screen, 100, 24).contains("E F F O R T"));
        press(&mut screen, KeyCode::Esc);
        typed(&mut screen, "/effort h");
        assert!(matches!(press(&mut screen, KeyCode::Enter),
            Some(Request::ChangeModel { model: None, effort: Some(e), .. }) if e == "high"));

        typed(&mut screen, "/e");
        press(&mut screen, KeyCode::Esc);
        assert!(!shown(&mut screen, 100, 24).contains("/exit"));
        assert_eq!(screen.editor.text(), "/e");
        typed(&mut screen, "x");
        assert!(!shown(&mut screen, 100, 24).contains("/exit"));
        press(&mut screen, KeyCode::Tab);
        assert_eq!(screen.editor.text(), "/exit");
        assert!(matches!(
            press(&mut screen, KeyCode::Enter),
            Some(Request::Close { .. })
        ));
    }

    #[test]
    fn enter_runs_a_plain_command_and_waits_for_the_text_of_another() {
        let mut screen = ready();
        typed(&mut screen, "/ne");
        assert!(press(&mut screen, KeyCode::Enter).is_some());
        assert!(matches!(
            &screen.session.close,
            Close::Pending {
                next: Next::New,
                ..
            }
        ));
        let mut screen = ready();
        typed(&mut screen, "/forg");
        assert!(press(&mut screen, KeyCode::Enter).is_none());
        assert_eq!(screen.editor.text(), "/forget ");
        // A command that works alone runs once its whole name is there.
        assert!(matches!(
            enter(&mut screen, "/plan"),
            Some(Request::SetMode { .. })
        ));
    }

    #[test]
    fn the_menu_fits_every_window_and_leaves_nothing_behind() {
        for (cols, height) in [(80, 24), (140, 40), (100, 24), (24, 12), (60, 8), (12, 4)] {
            for talking in [false, true] {
                let mut screen = ready();
                screen.recent = (1..5).map(|n| recent(&format!("job{n}"))).collect();
                if talking {
                    screen.session.log.notice("Hello");
                }
                let before = painted(&screen.frame(cols, height), cols);
                for text in ["/", "/e", "/resume ", "/model g", "/zzz"] {
                    screen.editor.set(text);
                    for _ in 0..30 {
                        press(&mut screen, KeyCode::Down);
                        let frame = screen.frame(cols, height);
                        painted(&frame, cols);
                        let chosen = |row: &Row| row.left.text().starts_with('\u{276f}');
                        let chosen = frame.rows.iter().filter(|row| chosen(row)).count();
                        let menu = height > 4 && !matches!(text, "/model g" | "/zzz");
                        assert!(!menu || chosen == 1, "{cols}x{height} {text}");
                        let (x, y) = frame.cursor.unwrap();
                        assert!(x < cols && y < height - 1);
                    }
                }
                screen.editor.clear();
                assert_eq!(painted(&screen.frame(cols, height), cols), before);
            }
        }
        // At the usual width no command or explanation is cut.
        let mut screen = ready();
        typed(&mut screen, "/");
        for _ in 0..40 {
            assert!(!shown(&mut screen, 80, 24).contains("..."));
            press(&mut screen, KeyCode::Down);
        }
    }

    #[test]
    fn a_mistyped_command_is_held_back_once_and_a_sentence_is_not() {
        let mut screen = ready();
        for text in ["/foo", "/modle gpt-6", "/clear up the tests"] {
            assert!(enter(&mut screen, text).is_none(), "{text}");
            assert_eq!(screen.editor.text(), text);
            let sent = press(&mut screen, KeyCode::Enter);
            assert!(matches!(&sent, Some(Request::Prompt { text: sent, .. }) if sent == text));
            screen = ready();
        }
        assert!(
            shown(
                &mut {
                    enter(&mut screen, "/modle x");
                    screen
                },
                100,
                24
            )
            .contains("Did you mean /model?")
        );
        for text in ["/usr/bin/env is missing", "/planning is hard", " /foo"] {
            let mut screen = ready();
            assert!(
                matches!(enter(&mut screen, text), Some(Request::Prompt { .. })),
                "{text}"
            );
        }
    }

    #[test]
    fn a_door_opens_without_a_slash_only_while_nothing_runs() {
        for (text, door, rest) in [
            ("fw why\nnow?", "fw", Some("why\nnow?")),
            ("fgsw build it", "fgsw", Some("build it")),
            ("FC check this", "fc", Some("check this")),
            ("/fcvs check this", "fcvs", Some("check this")),
            ("fwvs", "fwvs", None),
            ("/fusw", "fusw", None),
            ("/dw why?", "dw", Some("why?")),
            ("/dusw", "dusw", None),
            ("dgvs build it", "dgvs", Some("build it")),
        ] {
            let mut screen = ready();
            let sent = enter(&mut screen, text);
            assert!(
                matches!(&sent, Some(Request::UseSkill { skill, text, .. })
                    if skill == door && text.as_deref() == rest),
                "{text}: {sent:?}"
            );
            assert!(screen.editor.text().is_empty());
        }
        for text in [
            "further check",
            "full send",
            "/tmp/fw",
            "fwiw it works",
            "du -sh target",
        ] {
            let sent = enter(&mut ready(), text);
            assert!(
                matches!(&sent, Some(Request::Prompt { text: sent, .. }) if sent == text),
                "{text}: {sent:?}"
            );
        }
        let mut screen = ready();
        screen.session.run = Some("r".into());
        assert!(matches!(
            enter(&mut screen, "fw why?"),
            Some(Request::Words { text, when: When::Interrupt, .. }) if text == "fw why?"
        ));
    }

    #[test]
    fn work_in_progress_must_stop_before_a_switch() {
        let mut screen = ready();
        screen.session.run = Some("r".into());
        for text in [
            "/new",
            "/clear",
            "/exit",
            "/close",
            "/fork",
            "/resume x",
            "/compact",
        ] {
            assert!(enter(&mut screen, text).is_none(), "{text}");
            assert_eq!(screen.editor.text(), text);
            assert!(matches!(screen.session.close, Close::Idle));
        }
        assert!(shown(&mut screen, 100, 24).contains("Stop the work before using /new."));
        assert!(matches!(
            enter(&mut screen, "/stop"),
            Some(Request::Stop { .. })
        ));
        let mut screen = ready();
        for text in ["/stop", "/follow later", "/interrupt now"] {
            assert!(enter(&mut screen, text).is_none(), "{text}");
        }
        assert!(shown(&mut screen, 100, 24).contains("Already idle."));
    }

    #[test]
    fn resume_takes_a_listed_session_and_open_can_name_a_new_one() {
        let listed = || {
            let mut screen = ready();
            let session = |number: usize, id: &str, about: &str| Recent {
                number,
                about: Some(about.into()),
                ..recent(id)
            };
            screen.recent = vec![session(4, "s9", "Plum jam"), session(1, "s8", "Bread")];
            screen
        };
        let target = |screen: &Screen| match &screen.session.close {
            Close::Pending {
                next: Next::Open(id),
                ..
            } => Some(id.clone()),
            _ => None,
        };
        for (text, id) in [
            ("/resume s9", "s9"),
            ("/resume 1", "s8"),
            ("/open new", "new"),
        ] {
            let mut screen = listed();
            assert!(enter(&mut screen, text).is_some(), "{text}");
            assert_eq!(target(&screen).as_deref(), Some(id));
        }
        let mut screen = listed();
        assert!(enter(&mut screen, "/open current").is_none());
        assert_eq!(target(&screen), None);
        // Alone it lists them to choose from.
        assert!(enter(&mut screen, "/resume").is_none());
        assert_eq!(screen.job, Some(Job::Sessions { print: false }));
        assert!(shown(&mut screen, 100, 24).contains("\u{25cf} Plum jam"));
        press(&mut screen, KeyCode::Down);
        assert!(press(&mut screen, KeyCode::Enter).is_some());
        assert_eq!(target(&screen).as_deref(), Some("s8"));
    }

    #[test]
    fn resume_looks_again_before_it_gives_up_and_never_guesses() {
        let session = |number: usize, id: &str| Recent {
            number,
            ..recent(id)
        };
        let list = |sessions: &[Recent]| Finished::Sessions(Ok(sessions.to_vec()), false);
        // Another window has started it since this screen opened.
        let mut screen = ready();
        assert!(enter(&mut screen, "/resume later").is_none());
        assert_eq!(screen.job, Some(Job::Sessions { print: false }));
        assert!(screen.session.log.empty());
        assert!(screen.finished(list(&[session(1, "later")])).is_some());
        assert!(screen.editor.text().is_empty());
        assert!(matches!(&screen.session.close,
            Close::Pending { next: Next::Open(id), .. } if id == "later"));

        let mut screen = ready();
        assert!(enter(&mut screen, "/resume").is_none());
        assert!(screen.finished(list(&[session(1, "later")])).is_none());
        assert!(shown(&mut screen, 100, 24).contains("\u{25cf} later"));

        let mut screen = ready();
        assert!(enter(&mut screen, "/resume other").is_none());
        assert!(screen.finished(list(&[session(1, "later")])).is_none());
        assert!(shown(&mut screen, 100, 24).contains("No conversation matches other."));
        // A changed line no longer waits.
        assert!(enter(&mut screen, "/resume other").is_none());
        typed(&mut screen, "s");
        assert!(screen.finished(list(&[session(1, "other")])).is_none());
        assert!(matches!(screen.session.close, Close::Idle));

        // A number is not a guess at a title, listed or not.
        let mut screen = ready();
        let mut title = session(1, "s7");
        title.about = Some("Fix 2026 bugs".into());
        screen.recent = vec![title, session(2, "s8")];
        assert!(enter(&mut screen, "/resume 6").is_none());
        assert_eq!(screen.editor.text(), "/resume 6");
        assert!(matches!(screen.session.close, Close::Idle));
        assert!(enter(&mut screen, "/resume 2").is_some());
        assert!(matches!(&screen.session.close,
            Close::Pending { next: Next::Open(id), .. } if id == "s8"));

        // The ID of one and the number of the other.
        let mut screen = ready();
        screen.recent = vec![session(1, "2"), session(2, "s8")];
        assert!(enter(&mut screen, "/resume 2").is_none());
        assert!(shown(&mut screen, 100, 24).contains("More than one conversation matches 2."));
    }

    #[test]
    fn a_held_line_needs_its_second_enter_at_once() {
        let mut screen = ready();
        assert!(enter(&mut screen, "/foo").is_none());
        typed(&mut screen, "d");
        press(&mut screen, KeyCode::Backspace);
        assert_eq!(screen.editor.text(), "/foo");
        assert!(press(&mut screen, KeyCode::Enter).is_none());
        assert!(matches!(
            press(&mut screen, KeyCode::Enter),
            Some(Request::Prompt { .. })
        ));
    }

    fn chord(screen: &mut Screen, modifiers: KeyModifiers, code: KeyCode) -> Option<Request> {
        let key = crate::keys::normalize(KeyEvent::new(code, modifiers)).unwrap();
        screen.key(key, 100, 24)
    }

    #[test]
    fn ctrl_c_closes_then_clears_then_leaves_and_cleared_text_comes_back() {
        let close = |request| matches!(request, Some(Request::Close { .. }));
        let mut screen = ready();
        typed(&mut screen, "/e");
        assert!(screen.interrupt().is_none());
        assert_eq!(screen.editor.text(), "/e");
        assert!(!shown(&mut screen, 100, 24).contains("/exit"));
        assert!(screen.interrupt().is_none() && screen.editor.text().is_empty());
        typed(&mut screen, "Dear Mara");
        assert!(!shown(&mut screen, 100, 24).contains("again leaves"));
        assert!(screen.interrupt().is_none() && screen.editor.text().is_empty());
        for cols in [60, 160] {
            assert!(shown(&mut screen, cols, 28).contains("Ctrl+C again leaves."));
        }
        // Any other key takes that back, and the text is one key away.
        press(&mut screen, KeyCode::Up);
        assert_eq!(screen.editor.text(), "Dear Mara");
        assert!(!shown(&mut screen, 100, 24).contains("again leaves"));
        screen.interrupt();
        chord(&mut screen, KeyModifiers::CONTROL, KeyCode::Char('z'));
        assert_eq!(screen.editor.text(), "Dear Mara");
        screen.interrupt();
        assert!(close(screen.interrupt()));
        // Nothing was written, so the first key only asks.
        let mut screen = ready();
        assert!(screen.interrupt().is_none());
        assert!(close(screen.interrupt()));
        // A sheet closes before the text goes.
        let mut screen = choosing();
        screen.editor.set("kept");
        assert!(screen.interrupt().is_none() && screen.picker.is_none());
        assert_eq!(screen.editor.text(), "kept");
    }

    #[test]
    fn ctrl_d_leaves_unsent_text_only_the_second_time() {
        let ctrl_d = |screen: &mut Screen| {
            let sent = chord(screen, KeyModifiers::CONTROL, KeyCode::Char('ㅇ'));
            matches!(sent, Some(Request::Close { .. }))
        };
        assert!(ctrl_d(&mut ready()));
        let mut screen = ready();
        typed(&mut screen, "Dear Mara");
        assert!(!ctrl_d(&mut screen));
        assert!(shown(&mut screen, 100, 24).contains("Unsent text. Ctrl+D again leaves."));
        typed(&mut screen, "!");
        press(&mut screen, KeyCode::Backspace);
        assert!(!ctrl_d(&mut screen));
        assert!(ctrl_d(&mut screen));
    }

    #[test]
    fn up_moves_between_lines_first_and_then_through_what_was_sent() {
        let mut screen = ready();
        assert!(enter(&mut screen, "/effort low").is_some());
        for text in ["/login nobody sk-private", "/forget x"] {
            enter(&mut screen, text);
            screen.interrupt();
        }
        assert!(enter(&mut screen, "first\nsecond").is_some());
        screen.editor.set("a draft");
        for wide in [100, 200] {
            let mut go = |code: KeyCode| {
                screen.key(code.into(), wide, 24);
                screen.frame(wide, 24);
                screen.editor.text().to_owned()
            };
            assert_eq!(go(KeyCode::Up), "first\nsecond");
            assert_eq!(go(KeyCode::Up), "first\nsecond");
            // A command that comes back does not open its menu over the way.
            assert_eq!(go(KeyCode::Up), "/effort low");
            assert_eq!(go(KeyCode::Up), "/effort low");
            assert_eq!(go(KeyCode::Down), "first\nsecond");
            assert_eq!(go(KeyCode::Down), "a draft");
            assert_eq!(go(KeyCode::Down), "a draft");
        }
    }

    #[test]
    fn the_arrows_stay_in_the_input_beside_a_list_of_files() {
        let dir = tempfile::tempdir().unwrap();
        changed_files(dir.path());
        let mut screen = ready();
        screen.files = Files::scan(dir.path());
        enter(&mut screen, "sent");
        screen.session.log.notice("Hello");
        for code in [KeyCode::Up, KeyCode::Down, KeyCode::Up] {
            screen.key(code.into(), 200, 30);
            assert!(!screen.in_files);
        }
        assert_eq!(screen.editor.text(), "sent");
        screen.key(KeyCode::Tab.into(), 200, 30);
        assert!(screen.in_files);
        assert!(screen.interrupt().is_none() && !screen.in_files);
        assert_eq!(screen.editor.text(), "sent");
    }

    #[test]
    fn a_withdrawn_message_leaves_the_history_of_the_input() {
        use serde_json::json;
        let mut screen = ready();
        for (n, text) in [(2, "My plum address"), (4, "Thanks")] {
            let ask = enter(&mut screen, text).unwrap();
            let (run, message) = (format!("r{n}"), n.to_string());
            tell(
                &mut screen,
                json!({"type":"accepted","id":ask.id(),"run":run,"message":message}),
            );
            tell(
                &mut screen,
                json!({"type":"done","seq":n + 1,"run":run,"answer":"Ok"}),
            );
        }
        tell(
            &mut screen,
            json!({"type":"forgotten","id":90,"seq":2,"scope":"Gone."}),
        );
        for _ in 0..3 {
            press(&mut screen, KeyCode::Up);
            assert_eq!(screen.editor.text(), "Thanks");
        }
    }

    #[test]
    fn a_long_paste_is_folded_on_the_screen_and_goes_out_whole() {
        let mut screen = ready();
        let log = (0..30).map(|n| format!("줄 {n}\r\n")).collect::<String>();
        typed(&mut screen, "Why? ");
        screen.paste(&log);
        let page = shown(&mut screen, 100, 24);
        assert!(page.contains("( Why? [Pasted 30 lines]"), "{page}");
        let whole = format!("Why? {}", log.replace('\r', ""));
        assert!(matches!(press(&mut screen, KeyCode::Enter),
            Some(Request::Prompt { text, .. }) if text == whole));
        let mut screen = ready();
        // What nobody can read runs nothing, and the size still has its limit.
        let hidden = format!("/exit\n{}", "x\n".repeat(20));
        screen.paste(&hidden);
        assert!(matches!(press(&mut screen, KeyCode::Enter),
            Some(Request::Prompt { text, .. }) if text == hidden));
        let mut screen = ready();
        screen.paste(&"\"".repeat(524288));
        assert!(press(&mut screen, KeyCode::Enter).is_none());
        assert!(shown(&mut screen, 100, 24).contains("Message too large"));
        assert!(screen.editor.text().len() == 524288);
        // A line that waits for the conversation to open keeps its mark.
        let mut screen = Screen::default();
        screen.paste(&log);
        press(&mut screen, KeyCode::Enter);
        let mut editor = screen.draft();
        assert_eq!(editor.layout(80).rows, ["[Pasted 30 lines]"]);
        editor.apply(Edit::Delete(Way::Left), 80);
        assert!(editor.text().is_empty());
    }

    #[test]
    fn a_selection_is_marked_cell_by_cell_without_colors() {
        let mut screen = ready();
        typed(&mut screen, "가 나다");
        for _ in 0..2 {
            chord(&mut screen, KeyModifiers::SHIFT, KeyCode::Left);
        }
        let mut out = Vec::new();
        let frame = screen.frame(80, 24);
        frame.draw(&Frame::default(), None, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("( 가 \x1b[7m나다\x1b[0m"), "{text:?}");
        painted(&frame, 80);
        // A shortcut nobody knows neither types nor replaces.
        chord(&mut screen, KeyModifiers::SUPER, KeyCode::Char('ㅍ'));
        assert_eq!(screen.editor.text(), "가 나다");
        typed(&mut screen, "라");
        assert_eq!(screen.editor.text(), "가 라");
        chord(&mut screen, KeyModifiers::SUPER, KeyCode::Char('ㅋ'));
        assert_eq!(screen.editor.text(), "가 나다");
        chord(&mut screen, KeyModifiers::SUPER, KeyCode::Char('a'));
        press(&mut screen, KeyCode::Delete);
        assert!(screen.editor.text().is_empty());
    }

    #[test]
    fn a_command_inside_a_message_runs_only_when_someone_picks_it() {
        use serde_json::json;
        let menu = |screen: &mut Screen| shown(screen, 100, 24).contains("esc hide");
        let mut screen = ready();
        screen.session.model = Some("plum-2".into());
        typed(&mut screen, "Fix the login /eff");
        let page = shown(&mut screen, 100, 24);
        assert!(
            page.contains("/effort") && page.contains("enter send the message"),
            "{page}"
        );
        assert!(matches!(press(&mut screen, KeyCode::Enter),
            Some(Request::Prompt { text, .. }) if text == "Fix the login /eff"));

        for (typed_name, pick) in [("/eff", KeyCode::Down), ("/mod", KeyCode::Tab)] {
            let mut screen = ready();
            typed(
                &mut screen,
                &format!("Fix it\n{typed_name}").replace('\n', " "),
            );
            press(&mut screen, pick);
            assert!(press(&mut screen, KeyCode::Enter).is_none());
            assert!(screen.picker.is_some());
            assert_eq!(screen.editor.text(), "Fix it ");
            press(&mut screen, KeyCode::Esc);
            assert_eq!(screen.editor.text(), "Fix it ");
        }
        // The rest of the message stays on both sides of it.
        let mut screen = ready();
        screen.editor.set("before  after");
        for _ in 0..6 {
            press(&mut screen, KeyCode::Left);
        }
        typed(&mut screen, "/comp");
        press(&mut screen, KeyCode::Down);
        assert!(matches!(
            press(&mut screen, KeyCode::Enter),
            Some(Request::Compact { .. })
        ));
        assert_eq!(screen.editor.text(), "before  after");

        let mut screen = ready();
        typed(&mut screen, "Fix it");
        chord(&mut screen, KeyModifiers::SHIFT, KeyCode::Enter);
        typed(&mut screen, "now /sk");
        press(&mut screen, KeyCode::Tab);
        let ask = press(&mut screen, KeyCode::Enter).unwrap();
        tell(
            &mut screen,
            json!({"type":"skills","id":ask.id(),"skipped":0,"skills":[
            {"name":"tdd","about":"Test first","project":true}]}),
        );
        assert!(matches!(press(&mut screen, KeyCode::Enter),
            Some(Request::UseSkill { skill, text: Some(text), .. })
                if skill == "tdd" && text == "Fix it\nnow "));
        assert!(screen.editor.text().is_empty());

        // None of these is a command that someone types.
        for text in [
            "see https://example.com",
            "https://",
            "src/a.rs",
            "in src/eff",
            "at /Users/me",
            "/Users/me",
            "a/eff",
            "x /new",
            "x /exit",
            "x /forget",
            "x /logout",
            "x /login",
        ] {
            let mut screen = ready();
            let mut at = String::new();
            for c in text.chars() {
                typed(&mut screen, &c.to_string());
                at.push(c);
                let name = at.rsplit(' ').next().unwrap();
                // Up to here it could still become one.
                let could = ["/effort", "/model", "/compact", "/skill"]
                    .iter()
                    .any(|n| n.starts_with(name));
                let could = could && name.starts_with('/') || at.starts_with('/');
                assert!(could || !menu(&mut screen), "{at}");
            }
            assert!(!menu(&mut screen), "{text}");
            assert!(matches!(
                press(&mut screen, KeyCode::Enter),
                Some(Request::Prompt { .. })
            ));
        }
        for text in ["why /effort", "one\n/compact", "x /skill"] {
            let mut screen = ready();
            screen.paste(text);
            assert!(!menu(&mut screen), "{text}");
            assert!(matches!(press(&mut screen, KeyCode::Enter),
                Some(Request::Prompt { text: sent, .. }) if sent == text));
        }
        // During work only what can wait or be read is offered.
        let mut screen = busy();
        typed(&mut screen, "and /");
        let page = shown(&mut screen, 100, 24);
        assert!(page.contains("/effort") && !page.contains("/compact") && !page.contains("/skill"));
    }

    #[test]
    fn a_suggested_effort_stands_in_the_status_and_not_in_the_conversation() {
        use serde_json::json;
        let mut screen = ready();
        screen.session.log.notice("Hello");
        screen.session.model = Some("plum-2".into());
        screen.session.effort = Some("high".into());
        screen.session.tally.context = 42;
        let advice = |run: &str, effort: &str| json!({"type":"advice","run":run,"text":format!("Effort `{effort}` may suit"),"effort":effort});
        let ends = |screen: &Screen, text: &str| screen.status(100).0.text().contains(text);
        tell(&mut screen, advice("r", "low"));
        assert!(!shown(&mut screen, 100, 24).contains("may suit"));
        assert!(ends(
            &screen,
            "plum-2 high \u{b7} ctx 42 \u{b7} try /effort low    "
        ));
        // It is the first to go in a narrow window.
        let narrow = screen.status(30).0;
        assert!(narrow.text().contains("plum-2 high") && !narrow.text().contains("try"));
        // A new turn starts without it, and another run has nothing to say here.
        let ask = enter(&mut screen, "Go").unwrap();
        tell(
            &mut screen,
            json!({"type":"accepted","id":ask.id(),"run":"s","message":"2"}),
        );
        assert!(!ends(&screen, "try"));
        tell(&mut screen, advice("r", "low"));
        tell(&mut screen, advice("s", "high"));
        assert!(!ends(&screen, "try"));
        tell(&mut screen, advice("s", "medium"));
        assert!(ends(&screen, "try /effort medium"));
        tell(
            &mut screen,
            json!({"type":"model_changed","id":9,"model":"plum-3","effort":"high"}),
        );
        assert!(!ends(&screen, "try"));
        // Any other advice stays a line of the conversation.
        tell(
            &mut screen,
            json!({"type":"advice","run":"s","text":"No tool result shows it."}),
        );
        assert!(shown(&mut screen, 100, 24).contains("No tool result shows it."));
    }

    #[test]
    fn the_effort_changes_from_the_status_and_waits_for_the_end_of_the_work() {
        use serde_json::json;
        let mut screen = busy();
        screen.session.model = Some("plum-2".into());
        screen.session.effort = Some("high".into());
        let status = |screen: &Screen| screen.status(100).0.text().to_owned();
        for _ in 0..2 {
            assert!(chord(&mut screen, KeyModifiers::ALT, KeyCode::Char(',')).is_none());
        }
        assert!(status(&screen).contains("plum-2 high \u{2192} low next"));
        assert!(screen.editor.text().is_empty());
        assert!(screen.session.upkeep(false).is_none());
        // The same can be typed, and going back to the one in use drops it.
        assert!(enter(&mut screen, "/effort high").is_none());
        assert!(!status(&screen).contains("next"));
        enter(&mut screen, "/effort");
        press(&mut screen, KeyCode::Left);
        assert!(press(&mut screen, KeyCode::Enter).is_none() && screen.picker.is_none());
        assert!(status(&screen).contains("high \u{2192} medium next"));
        tell(
            &mut screen,
            json!({"type":"done","seq":9,"run":"r","answer":"Mapped."}),
        );
        let change = screen.session.upkeep(false).unwrap();
        assert!(
            matches!(&change, Request::ChangeModel { model: None, effort: Some(e), .. } if e == "medium")
        );
        assert!(screen.session.upkeep(false).is_none());
        // A choice made meanwhile goes out after the answer, and a refusal ends it.
        chord(&mut screen, KeyModifiers::ALT, KeyCode::Char('.'));
        tell(
            &mut screen,
            json!({"type":"model_changed","id":change.id(),"model":"plum-2","effort":"medium"}),
        );
        let change = screen.session.upkeep(false).unwrap();
        assert!(matches!(&change, Request::ChangeModel { effort: Some(e), .. } if e == "high"));
        tell(
            &mut screen,
            json!({"type":"error","id":change.id(),"run":null,"code":"invalid","cause":"No such effort"}),
        );
        assert!(screen.session.upkeep(false).is_none());
        assert!(!status(&screen).contains("next"));

        // Without a setting the status still names it, and a click opens the sheet.
        let mut screen = ready();
        screen.folder = "/\u{d55c}".into();
        screen.session.model = Some("plum-2".into());
        for talking in [false, true] {
            if talking {
                screen.session.log.notice("Hello");
            }
            let frame = screen.frame(100, 24);
            let row = &frame.rows[23];
            let text = row.left.text();
            let column = row.x + width(&text[..text.find("default").unwrap()]);
            for (column, opens) in [
                (column - 1, false),
                (column + 7, false),
                (column, true),
                (column + 6, true),
            ] {
                screen.click(column, 23);
                assert_eq!(screen.picker.is_some(), opens, "{column}");
                screen.click(column, 23);
                assert!(screen.picker.is_none());
            }
        }
        // With nothing running it goes out at once.
        assert!(
            matches!(chord(&mut screen, KeyModifiers::ALT, KeyCode::Char('.')),
            Some(Request::ChangeModel { model: None, effort: Some(e), .. }) if e == "low")
        );
    }

    #[test]
    fn a_held_modifier_answers_no_question_and_edits_only_an_open_reason() {
        let mut screen = reviewing();
        screen.editor.set("unsent");
        screen.frame(160, 8);
        for modifiers in [
            KeyModifiers::ALT,
            KeyModifiers::SUPER,
            KeyModifiers::CONTROL,
            KeyModifiers::SHIFT,
        ] {
            for code in [
                KeyCode::Enter,
                KeyCode::Tab,
                KeyCode::Esc,
                KeyCode::Char('r'),
                KeyCode::Char('z'),
                KeyCode::Backspace,
            ] {
                assert!(
                    chord(&mut screen, modifiers, code).is_none(),
                    "{modifiers:?} {code:?}"
                );
                screen.frame(160, 8);
                assert!(screen.session.question().unwrap().note().is_none());
            }
        }
        press(&mut screen, KeyCode::Char('r'));
        typed(&mut screen, "not now");
        chord(&mut screen, KeyModifiers::ALT, KeyCode::Backspace);
        chord(&mut screen, KeyModifiers::ALT, KeyCode::Enter);
        typed(&mut screen, "later");
        for modifiers in [KeyModifiers::SUPER, KeyModifiers::CONTROL] {
            assert!(chord(&mut screen, modifiers, KeyCode::Enter).is_none());
        }
        assert!(matches!(press(&mut screen, KeyCode::Enter),
            Some(Request::Decision { allow: false, refusal_reason: Some(words), .. })
                if words == "not \nlater"));
        assert_eq!(screen.editor.text(), "unsent");
    }

    #[test]
    fn stopping_work_never_waits_for_unsent_text() {
        let mut screen = busy();
        typed(&mut screen, "and then");
        assert!(matches!(screen.interrupt(), Some(Request::Stop { .. })));
        assert_eq!(screen.editor.text(), "and then");
    }

    #[test]
    fn skill_names_arrive_quietly_for_the_menu() {
        let mut screen = ready();
        let ask = typed(&mut screen, "/skill ").unwrap();
        // A failed load is tried again, without a message nobody asked for.
        let failed = Event::Error {
            id: Some(ask.id()),
            run: None,
            code: "unavailable".into(),
            cause: "No list".into(),
        };
        screen.session.receive(failed).unwrap();
        assert!(screen.session.log.empty());
        let ask = typed(&mut screen, "t").unwrap();
        let skill = |name: &str| psys::protocol::SkillView {
            name: name.into(),
            about: "Test first".into(),
            project: false,
        };
        let skills = |id| Event::Skills {
            id,
            skills: vec![skill("aim"), skill("tdd")],
            skipped: 0,
            left_out: Vec::new(),
        };
        screen.session.receive(skills(ask.id())).unwrap();
        assert!(screen.session.log.empty());
        assert!(shown(&mut screen, 100, 24).contains("\u{276f} tdd"));
        assert!(matches!(press(&mut screen, KeyCode::Enter),
            Some(Request::UseSkill { skill, .. }) if skill == "tdd"));
        let ask = enter(&mut screen, "/skills").unwrap();
        screen.session.receive(skills(ask.id())).unwrap();
        assert!(!screen.session.log.empty());
    }

    fn routes(id: u64) -> serde_json::Value {
        use serde_json::json;
        let model =
            |id: &str, efforts: &[&str]| json!({"id":id,"window":272_000,"efforts":efforts});
        let all = ["minimal", "low", "medium", "high", "xhigh", "max"];
        json!({"type":"models","id":id,"routes":[
            {"name":"ChatGPT subscription","accounts":["work"],"active":true,"source":"listed","models":[
                model("plum-3", &all), model("plum-2", &all), model("plum-mini", &["low","medium"])]},
            {"name":"Claude subscription","active":false,"source":"unlisted",
             "setting":"PSYCHE_GATEWAY=claude-subscription","models":[]}]})
    }

    /// The model sheet over a short conversation, with its list.
    fn choosing() -> Screen {
        let mut screen = ready();
        screen.session.log.notice("Hello");
        screen.session.model = Some("plum-2".into());
        screen.session.effort = Some("low".into());
        assert!(enter(&mut screen, "/model").is_none());
        assert!(screen.editor.text().is_empty());
        assert!(shown(&mut screen, 100, 24).contains("Asking for the other models"));
        let ask = screen.session.upkeep(false).unwrap();
        assert!(matches!(ask, Request::Models { .. }));
        assert!(screen.session.upkeep(false).is_none());
        tell(&mut screen, routes(ask.id()));
        screen
    }

    #[test]
    fn the_model_sheet_filters_and_applies_a_model_with_its_effort_at_once() {
        let mut screen = choosing();
        let page = shown(&mut screen, 100, 24);
        for text in [
            "M O D E L",
            " plum-2 \u{b7} low ",
            "ChatGPT subscription \u{b7} work",
            "\u{258e} \u{25cf} plum-2",
            "\u{2713} current",
            "needs PSYCHE_GATEWAY=claude-subscription",
            "\u{25cc}\u{2501}\u{2501}\u{2501}",
            "low  Quick answers",
        ] {
            assert!(page.contains(text), "{text}: {page}");
        }
        // The other subscription cannot be selected.
        for expected in ["plum-mini", "plum-3", "plum-2"] {
            press(&mut screen, KeyCode::Down);
            let page = shown(&mut screen, 100, 24);
            assert!(page.contains(&format!("\u{25cf} {expected}")), "{page}");
        }
        // Every word counts, also of the provider.
        typed(&mut screen, "chatgpt 3");
        let page = shown(&mut screen, 100, 24);
        assert!(page.contains("\u{25cf} plum-3") && !page.contains("plum-mini"));
        press(&mut screen, KeyCode::Right);
        press(&mut screen, KeyCode::Right);
        assert!(screen.editor.text().is_empty());
        let change = press(&mut screen, KeyCode::Enter).unwrap();
        assert!(
            matches!(&change, Request::ChangeModel { model: Some(m), effort: Some(e), .. }
            if m == "plum-3" && e == "high")
        );
        assert!(screen.picker.is_none());
        // Only the core's answer changes the screen.
        assert!(screen.status(100).0.text().contains("plum-2 low"));
        let changed = Event::ModelChanged {
            id: change.id(),
            model: "plum-3".into(),
            effort: Some("high".into()),
            provider: None,
            window: None,
        };
        screen.session.receive(changed).unwrap();
        assert!(screen.status(100).0.text().contains("plum-3 high"));
        let page = shown(&mut screen, 160, 24);
        assert!(page.contains("Model    plum-3") && page.contains("Effort   high"));
    }

    #[test]
    fn a_direct_argument_skips_the_sheets_and_escape_changes_nothing() {
        let mut screen = ready();
        assert!(matches!(enter(&mut screen, "/model foo"),
            Some(Request::ChangeModel { model: Some(m), effort: None, .. }) if m == "foo"));
        assert!(matches!(enter(&mut screen, "/effort high"),
            Some(Request::ChangeModel { model: None, effort: Some(e), .. }) if e == "high"));
        assert!(screen.picker.is_none());
        for command in ["/model", "/effort", "/resume", "/skill"] {
            let mut screen = choosing();
            press(&mut screen, KeyCode::Esc);
            let before = shown(&mut screen, 100, 24);
            enter(&mut screen, command);
            for key in [KeyCode::Right, KeyCode::Up, KeyCode::Char('z')] {
                assert!(press(&mut screen, key).is_none());
            }
            assert!(screen.picker.is_some(), "{command}");
            press(&mut screen, KeyCode::Esc);
            assert!(screen.picker.is_none());
            assert_eq!(shown(&mut screen, 100, 24), before);
            assert_eq!(screen.session.model.as_deref(), Some("plum-2"));
            assert_eq!(screen.session.effort.as_deref(), Some("low"));
        }
        // Applying what is already in use asks for nothing.
        let mut screen = choosing();
        assert!(press(&mut screen, KeyCode::Enter).is_none());
        assert!(screen.picker.is_none());
    }

    #[test]
    fn a_name_outside_the_list_can_be_typed_and_a_refused_list_does_not_block_it() {
        let mut screen = choosing();
        typed(&mut screen, "team/plum");
        assert!(shown(&mut screen, 100, 24).contains("use this ID as typed"));
        assert!(matches!(press(&mut screen, KeyCode::Enter),
            Some(Request::ChangeModel { model: Some(m), .. }) if m == "team/plum"));
        let mut screen = ready();
        screen.session.model = Some("plum-2".into());
        enter(&mut screen, "/model");
        let ask = screen.session.upkeep(false).unwrap();
        tell(
            &mut screen,
            serde_json::json!({"type":"error","id":ask.id(),"run":null,"code":"invalid","cause":"No list"}),
        );
        assert!(screen.session.log.empty());
        screen.paste("plum-9\nsecond line");
        assert!(matches!(press(&mut screen, KeyCode::Enter),
            Some(Request::ChangeModel { model: Some(m), .. }) if m == "plum-9"));
    }

    #[test]
    fn a_new_effort_keeps_a_model_that_the_last_list_lacks() {
        let mut screen = choosing();
        press(&mut screen, KeyCode::Esc);
        // As after `/model team/plum`. The list on hand is older.
        screen.session.model = Some("team/plum".into());
        enter(&mut screen, "/model");
        let page = shown(&mut screen, 100, 24);
        assert!(page.contains("\u{25cf} team/plum") && page.contains("\u{2713} current"));
        press(&mut screen, KeyCode::Right);
        assert!(matches!(press(&mut screen, KeyCode::Enter),
            Some(Request::ChangeModel { model, .. }) if model.as_deref().is_none_or(|m| m == "team/plum")));
    }

    #[test]
    fn the_menu_leaves_room_for_the_name_of_a_new_session() {
        let mut screen = ready();
        typed(&mut screen, "/ope");
        assert!(press(&mut screen, KeyCode::Enter).is_none());
        assert_eq!(screen.editor.text(), "/open ");
        assert!(screen.picker.is_none());
    }

    #[test]
    fn the_wheel_moves_the_sheet_only_while_the_pointer_is_on_it() {
        let mut screen = choosing();
        let page = shown(&mut screen, 100, 24);
        let row = |text: &str| page.lines().position(|line| line.contains(text)).unwrap();
        for away in [row("Send a message"), 23, row("Hello")] {
            screen.wheel(5, away, false);
            assert!(shown(&mut screen, 100, 24).contains("\u{25cf} plum-2"));
        }
        screen.wheel(5, row("plum-3"), false);
        assert!(shown(&mut screen, 100, 24).contains("\u{25cf} plum-mini"));
    }

    #[test]
    fn the_dial_offers_only_what_the_selected_model_takes() {
        let mut screen = choosing();
        typed(&mut screen, "mini");
        for _ in 0..6 {
            press(&mut screen, KeyCode::Right);
        }
        assert!(shown(&mut screen, 100, 24).contains("medium  Balances"));
        assert!(matches!(press(&mut screen, KeyCode::Enter),
            Some(Request::ChangeModel { effort: Some(e), .. }) if e == "medium"));
        // Tab gives the arrows and numbers to the dial, and back.
        let mut screen = choosing();
        press(&mut screen, KeyCode::Tab);
        press(&mut screen, KeyCode::Char('5'));
        let page = shown(&mut screen, 100, 24);
        assert!(page.contains("\u{258e} E F F O R T") && page.contains("xhigh  Thinks"));
        assert!(page.contains("\u{25cf} plum-2"));
        press(&mut screen, KeyCode::Down);
        press(&mut screen, KeyCode::Tab);
        press(&mut screen, KeyCode::Down);
        assert!(shown(&mut screen, 100, 24).contains("\u{25cf} plum-mini"));
    }

    #[test]
    fn the_effort_sheet_moves_with_keys_wheel_and_click() {
        let mut screen = ready();
        screen.session.log.notice("Hello");
        screen.session.model = Some("plum-2".into());
        enter(&mut screen, "/effort");
        let page = shown(&mut screen, 100, 24);
        for text in [
            "plum-2 \u{b7} default",
            "default \u{2713}",
            "xhigh",
            "1-5 jump",
        ] {
            assert!(page.contains(text), "{text}: {page}");
        }
        // There is no text to type here, so no cursor.
        assert_eq!(screen.frame(100, 24).cursor, None);
        let level = |screen: &mut Screen| {
            let frame = screen.frame(100, 24);
            let row = frame
                .rows
                .iter()
                .find(|r| r.left.text().starts_with('\u{258e}'));
            let row = row.unwrap().left.text().to_owned();
            row.split_whitespace().nth(1).unwrap().to_owned()
        };
        for (key, expected) in [
            (KeyCode::Left, "default"),
            (KeyCode::Right, "low"),
            (KeyCode::Up, "medium"),
            (KeyCode::Char('4'), "high"),
            (KeyCode::Char('9'), "high"),
            (KeyCode::End, "xhigh"),
            (KeyCode::Right, "xhigh"),
            (KeyCode::Down, "high"),
        ] {
            assert!(press(&mut screen, key).is_none());
            assert_eq!(level(&mut screen), expected, "{key:?}");
        }
        let frame = screen.frame(100, 24);
        let names = frame
            .rows
            .iter()
            .position(|r| r.left.text().contains("medium  "));
        let names = names.unwrap();
        let text = frame.rows[names].left.text();
        let column = width(&text[..text.find("low").unwrap()]);
        screen.wheel(column, names, true);
        assert_eq!(level(&mut screen), "xhigh");
        screen.click(column, names);
        assert_eq!(level(&mut screen), "low");
        assert!(matches!(press(&mut screen, KeyCode::Enter),
            Some(Request::ChangeModel { model: None, effort: Some(e), .. }) if e == "low"));
        let changed =
            serde_json::json!({"type":"model_changed","id":1,"model":"plum-2","effort":"low"});
        tell(&mut screen, changed);
        // An unusual setting in use keeps its place on the gauge.
        screen.session.effort = Some("max".into());
        enter(&mut screen, "/effort");
        assert_eq!(level(&mut screen), "max");
    }

    #[test]
    fn the_session_sheet_finds_opens_and_marks_the_open_one() {
        let mut screen = ready();
        let session = |id: &str, about: &str, here: bool| Recent {
            about: Some(about.into()),
            folder: Some("/work/orchard".into()),
            here,
            ..recent(id)
        };
        screen.recent = vec![
            session("current", "Now", true),
            session("s8", "Bread", true),
            session("s9", "Plum jam", false),
        ];
        enter(&mut screen, "/resume");
        let page = shown(&mut screen, 100, 24);
        for text in [
            "S E S S I O N",
            "This folder",
            "Other folders",
            "in orchard",
        ] {
            assert!(page.contains(text), "{text}: {page}");
        }
        let open = page.lines().find(|row| row.contains("Now")).unwrap();
        assert!(open.contains("\u{2713} current"));
        // The wheel stops at the end instead of starting over.
        let row = page.lines().position(|row| row.contains("Bread")).unwrap();
        for _ in 0..9 {
            screen.wheel(5, row, false);
        }
        assert!(shown(&mut screen, 100, 24).contains("\u{25cf} Plum jam"));
        screen.click(5, row);
        assert!(shown(&mut screen, 100, 24).contains("\u{25cf} Bread"));
        typed(&mut screen, "xq");
        assert!(shown(&mut screen, 100, 24).contains("Nothing matches."));
        assert!(press(&mut screen, KeyCode::Enter).is_none());
        press(&mut screen, KeyCode::Backspace);
        press(&mut screen, KeyCode::Backspace);
        typed(&mut screen, "JAM");
        assert!(press(&mut screen, KeyCode::Enter).is_some());
        assert!(matches!(&screen.session.close,
            Close::Pending { next: Next::Open(id), .. } if id == "s9"));
    }

    #[test]
    fn the_skill_sheet_waits_for_the_names_and_gives_the_chosen_one() {
        let mut screen = ready();
        let ask = enter(&mut screen, "/skill").unwrap();
        assert!(matches!(ask, Request::Skills { .. }));
        assert!(shown(&mut screen, 100, 24).contains("Asking for the skills"));
        tell(
            &mut screen,
            serde_json::json!({"type":"skills","id":ask.id(),"skipped":0,"skills":[
                {"name":"aim","about":"Find the goal","project":false},
                {"name":"tdd","about":"Test first","project":true}]}),
        );
        let page = shown(&mut screen, 100, 24);
        assert!(page.contains("\u{25cf} tdd") && page.contains("This project"));
        typed(&mut screen, "goal");
        assert!(matches!(press(&mut screen, KeyCode::Enter),
            Some(Request::UseSkill { skill, text: None, .. }) if skill == "aim"));
    }

    #[test]
    fn a_sheet_waits_behind_a_question_and_work_must_stop_before_a_change() {
        use serde_json::json;
        let mut screen = busy();
        screen.session.model = Some("plum-2".into());
        enter(&mut screen, "/model");
        typed(&mut screen, "plum-9");
        assert!(press(&mut screen, KeyCode::Enter).is_none());
        assert!(shown(&mut screen, 100, 24).contains("Stop the work first"));
        tell(
            &mut screen,
            json!({"type":"permission","run":"r","seq":9,"proposed":8,"act":1,"revision":1,
                "permission":"p","call":"c","tool":"shell","arguments":"echo","reason":"permission"}),
        );
        assert!(!shown(&mut screen, 100, 24).contains("M O D E L"));
        assert!(matches!(
            press(&mut screen, KeyCode::Enter),
            Some(Request::Decision { allow: false, .. })
        ));
        assert!(shown(&mut screen, 100, 24).contains("M O D E L"));
        // Stopping comes before closing the sheet.
        assert!(matches!(screen.interrupt(), Some(Request::Stop { .. })));
        tell(&mut screen, json!({"type":"stopped","seq":40,"run":"r"}));
        assert!(screen.interrupt().is_none() && screen.picker.is_none());
        assert!(screen.interrupt().is_none());
        assert!(matches!(screen.interrupt(), Some(Request::Close { .. })));
    }

    #[test]
    fn every_sheet_fits_every_window_and_keeps_one_selection_in_sight() {
        use serde_json::json;
        let long = "\u{d55c}\u{ae00} plum ".repeat(30);
        for talking in [false, true] {
            for (cols, height) in [
                (140, 40),
                (160, 24),
                (80, 24),
                (100, 24),
                (60, 12),
                (38, 9),
                (24, 6),
                (12, 4),
                (10, 3),
            ] {
                let mut screen = choosing();
                if !talking {
                    screen.session.log = crate::transcript::Transcript::default();
                }
                screen.recent = (0..40)
                    .map(|n| Recent {
                        about: Some(format!("{n} {long}")),
                        here: n < 20,
                        ..recent(&format!("job{n}"))
                    })
                    .collect();
                tell(
                    &mut screen,
                    json!({"type":"skills","id":90,"skipped":0,"skills":(0..40).map(|n|
                        json!({"name":format!("skill-{n}"),"about":long,"project":n < 3})).collect::<Vec<_>>()}),
                );
                for command in ["/model", "/effort", "/resume", "/skill"] {
                    screen.picker = None;
                    enter(&mut screen, command);
                    for key in [
                        KeyCode::Down,
                        KeyCode::PageDown,
                        KeyCode::PageDown,
                        KeyCode::End,
                        KeyCode::PageUp,
                        KeyCode::Up,
                        KeyCode::Home,
                        KeyCode::Tab,
                    ] {
                        press(&mut screen, key);
                        let frame = screen.frame(cols, height);
                        let rows = painted(&frame, cols);
                        let rail = |row: &&Row| row.left.text().starts_with('\u{258e}');
                        let marked = frame.rows.iter().filter(rail).count();
                        assert!(
                            marked >= 1 || height <= 4,
                            "{command} {cols}x{height} {key:?}: {rows:#?}"
                        );
                        if let Some((x, y)) = frame.cursor {
                            assert!(x < frame.split && y < height, "{command} {cols}x{height}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn without_colors_the_sheet_still_tells_its_parts_apart() {
        let mut screen = choosing();
        press(&mut screen, KeyCode::Down);
        let frame = screen.frame(80, 24);
        let mut out = Vec::new();
        frame.draw(&Frame::default(), None, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            !text.contains("\x1b[38") && !text.contains("\x1b[48") && !text.contains("\x1b[1m")
        );
        for mark in [
            "\u{258e} \u{25cf} plum-mini",
            "\u{2713} current",
            "\u{25d4}\u{2500}",
        ] {
            assert!(text.contains(mark), "{mark}");
        }
    }

    #[test]
    fn a_long_reference_opens_at_its_top() {
        let mut screen = ready();
        assert!(enter(&mut screen, "/help").is_none());
        assert!(screen.editor.text().is_empty());
        let page = shown(&mut screen, 80, 24);
        assert!(page.contains("/new, /clear") && !page.contains("Ctrl+O"));
        let found = (0..8).any(|_| {
            press(&mut screen, KeyCode::PageDown);
            shown(&mut screen, 80, 24).contains("Ctrl+O")
        });
        assert!(found);
    }

    #[test]
    fn requested_answers_are_shown_and_say_what_applies() {
        let mut screen = ready();
        let ask = enter(&mut screen, "/status").unwrap();
        let status = |id| Event::Status {
            id,
            run: None,
            model: Some("plum-1".into()),
            effort: None,
            provider: None,
            window: Some(1000),
            tally: None,
        };
        screen.session.receive(status(ask.id())).unwrap();
        let page = shown(&mut screen, 80, 24);
        assert!(page.contains("Model    plum-1") && page.contains("State    idle"));
        let ask = enter(&mut screen, "/history").unwrap();
        let message = |seq, role, text: &str| psys::protocol::VisibleMessage {
            seq,
            role,
            text: text.into(),
        };
        let messages = vec![
            message(Some(7), psys::protocol::Role::User, "Pick\nplums"),
            message(None, psys::protocol::Role::Assistant, "Picked"),
        ];
        let id = ask.id();
        screen
            .session
            .receive(Event::History {
                id,
                messages,
                list: vec![],
            })
            .unwrap();
        assert!(shown(&mut screen, 80, 24).contains("7  you  Pick plums"));
        let changed = Event::ModelChanged {
            id: 9,
            model: "plum-2".into(),
            effort: Some("high".into()),
            provider: None,
            window: None,
        };
        screen.session.receive(changed).unwrap();
        assert!(screen.status(100).0.text().contains("plum-2"));
    }
}
