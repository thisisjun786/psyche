// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    editor::Editor,
    files::Files,
    session::Session,
    style::{Ink, Line, Theme, keys},
};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{KeyCode, KeyEvent, KeyModifiers},
    queue,
    terminal::{Clear, ClearType},
};
use psys::protocol::Request;
use std::io::{self, Write};

const WIDE: usize = 160;
/// The conversation's share of a window wide enough for the side panel.
const CONVERSATION: usize = 108;
const LARGE: &[&str] = &[
    "⠀⠀⠀⠀⠀⣀⣀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⣀⣀⠀⠀⠀⠀⠀",
    "⠀⠀⢠⣾⠿⠛⠛⠛⠛⠷⢦⣄⡀⠀⠀⠈⠳⣄⠀⠀⣠⠞⠁⠀⠀⢀⣠⡴⠾⠛⠛⠛⠛⠿⣷⡄⠀⠀",
    "⠀⠀⢿⡏⠀⢐⢔⢕⢕⢔⢄⢌⠙⢷⣄⠀⠀⠙⣆⣰⠋⠀⠀⣠⡾⠋⢁⢔⢔⢕⢕⢕⢄⠀⢹⡿⠀⠀",
    "⠀⠀⠘⣿⡀⠑⢕⢵⣿⣿⣷⣕⢕⢄⠙⢷⡄⠀⢻⡟⠀⢠⡾⠋⢀⢔⣵⣷⣿⣿⢗⢕⠅⢀⣿⠃⠀⠀",
    "⠀⠀⠀⠈⠻⣦⡀⠑⢝⢝⢟⢟⢕⢕⠄⠘⣿⡄⢸⡇⢠⣿⠃⢐⢕⢕⢝⢟⢟⢕⠕⢁⣴⠟⠁⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠈⠙⠶⣤⣁⡑⠑⠑⠁⢀⣰⣿⠇⢸⡇⠸⣿⣆⡀⠁⠑⠑⢁⣁⣤⠶⠋⠁⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠀⠀⠀⠉⢙⡿⠿⠿⠛⠻⣷⡀⢸⡇⢀⣾⠟⠛⠿⠿⢿⡋⠉⠀⠀⠀⠀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠀⠀⢀⡼⢋⣴⣾⣿⣿⡄⢸⡇⢸⡇⢸⡇⢠⣿⣿⣷⣦⡙⢧⡀⠀⠀⠀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠀⠀⣾⠁⣾⣿⣿⣿⠟⢠⡟⠀⢸⡇⠀⢻⡄⠻⣿⣿⣿⣷⠈⣷⠀⠀⠀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠀⠀⢿⣄⡈⠛⢋⣡⡴⠋⠀⠀⠈⠁⠀⠀⠙⢦⣌⡙⠛⢁⣠⡿⠀⠀⠀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠀⠀⠀⠉⠛⠛⠉⠁⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠈⠉⠛⠛⠉⠀⠀⠀⠀⠀⠀⠀⠀⠀",
];
const SMALL: &[&str] = &[
    "⠀⠀⣀⣀⣀⣀⠀⠀⠀⡀⠀⠀⢀⠀⠀⠀⣀⣀⣀⣀⠀⠀",
    "⠀⢸⡏⢀⢔⣄⢍⠲⣄⠈⢢⡔⠁⣠⢖⢉⣔⢔⢄⢹⡇⠀",
    "⠀⠀⠳⣔⠝⢿⢷⢕⠌⣧⢸⡇⣼⢁⢕⢿⢟⠕⣡⠞⠀⠀",
    "⠀⠀⠀⠈⠑⠢⢥⣥⡤⣟⢸⡇⣻⢤⣥⡥⠕⠊⠁⠀⠀⠀",
    "⠀⠀⠀⠀⠀⡔⣱⣾⡷⢸⢸⡇⡇⢾⣷⣎⢢⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⢧⣙⣋⠕⠁⠈⠁⠈⠪⣙⣋⡼⠀⠀⠀⠀⠀",
];
const TITLE: &str = "PSYCHE SYSTEM";
/// The cells left free on each side of the conversation and the status.
const MARGIN: usize = 2;

#[derive(Default)]
pub struct Screen {
    pub session: Session,
    pub editor: Editor,
    pub files: Files,
    pub folder: String,
    pub recent: Vec<(String, String)>,
    pub in_files: bool,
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
        self.session.log.empty() && self.session.run.is_none()
    }

    fn status(&self, cols: usize) -> Line {
        let s = &self.session;
        if self.editor.text() == "/" {
            return if s.run.is_some() {
                keys(&[("/interrupt TEXT", "redirect"), ("/stop", "stop")], cols)
            } else {
                let plan = ("/plan", "plan first");
                let skills = ("/skills", "list skills");
                let leave = ("/close", "leave");
                keys(&[plan, skills, ("/open ID", "switch"), leave], cols)
            };
        }
        let mut state = Line::default();
        if s.planning {
            state.push(Ink::Mark, "PLAN  ");
        }
        if s.stopping.is_some() {
            state.push(Ink::Waiting, "Stopping...");
        } else if s.waiting() {
            state.push(Ink::Waiting, "Waiting...");
        } else if s.run.is_some() {
            state.push(Ink::Accent, "Working  ");
            state.append(&keys(&[("ctrl+c", "stop")], usize::MAX));
        } else {
            state.append(&Line::new(Ink::Muted, &s.name).clip(cols / 2));
        }
        let usage = if s.usage.is_empty() {
            "model pending  -- tokens"
        } else {
            &s.usage
        };
        let join = |a: &Line, b: &Line| {
            let mut line = a.clone();
            line.push(Ink::Muted, "   ");
            line.append(b);
            line
        };
        // The state and stop hint matter most. In a narrow window the command
        // hint goes first, then the path shrinks, then Git and usage give way.
        let mut info = state;
        let fits = |part: &Line, info: &Line| part.width() + info.width() + 3 <= cols;
        for part in [
            Line::new(Ink::Muted, usage),
            self.files.summary().clip(cols / 3),
        ] {
            if fits(&part, &info) {
                info = join(&part, &info);
            }
        }
        let room = cols.saturating_sub(info.width() + 3);
        let path = Line::new(Ink::Muted, &self.folder);
        // A few cells of a path say nothing.
        if !path.is_empty() && room >= path.width().min(12) {
            info = join(&path.clip(room), &info);
        }
        let commands = keys(&[("/", "commands")], usize::MAX);
        if s.run.is_none() && fits(&commands, &info) {
            info = join(&info, &commands);
        }
        info.clip(cols)
    }

    /// Shown while the composer is empty.
    fn placeholder(&self) -> &'static str {
        if self.session.run.is_some() {
            "Add a follow-up"
        } else if self.opening() {
            "What should we work on?"
        } else {
            "Send a message"
        }
    }

    /// Put the conversation in the rows above `bottom`.
    fn conversation(&mut self, frame: &mut Frame, bottom: usize) {
        let room = frame.split.saturating_sub(MARGIN * 2);
        let view = self.session.log.view(room, bottom);
        for (row, line) in frame.rows.iter_mut().zip(view) {
            if line.tint {
                row.left = line.band(frame.split);
            } else {
                row.x = MARGIN;
                row.left = line.clip(room);
            }
        }
    }

    /// Put the changed files beside the conversation in the rows above `bottom`.
    fn side_panel(&self, frame: &mut Frame, cols: usize, bottom: usize) {
        let rail = Line::new(Ink::Muted, "\u{2502}  ");
        let focus = Line::new(Ink::Accent, "\u{276f}  ");
        let room = cols - frame.split - rail.width();
        let mut side = self.files.rows(room, bottom).into_iter();
        for (n, row) in frame.rows.iter_mut().take(bottom).enumerate() {
            let focused = self.in_files && n == 0;
            row.right = if focused { &focus } else { &rail }.clone();
            row.right.append(&side.next().unwrap_or_default());
        }
    }

    pub fn frame(&mut self, cols: usize, height: usize) -> Frame {
        let mut frame = Frame {
            split: cols,
            ..Frame::default()
        };
        frame.rows.resize_with(height, Row::default);
        let opening = self.opening();
        let panel = !opening && cols >= WIDE;
        if let Some(question) = self.session.question() {
            let asked = question.rows(cols, height);
            let bottom = height.saturating_sub(asked.len());
            frame.cursor = question.cursor.map(|(x, y)| (x, bottom + y));
            for (row, line) in frame.rows[bottom..].iter_mut().zip(asked) {
                row.left = line;
            }
            // The rows above keep their width, so nothing rewraps after the answer.
            if panel {
                frame.split = CONVERSATION;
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
        if !panel {
            self.in_files = false;
        }
        frame.split = if panel { CONVERSATION } else { cols };
        let area = if opening { cols.min(100) } else { frame.split };
        let x = (frame.split - area) / 2;
        let (rows, cursor, column) = self.editor.layout(area - 4);
        let count = rows.len().min(height - 2);
        let first = (cursor + 1).saturating_sub(count);
        // The composer ends above this row. The status always has the last one.
        let mut bottom = height - 1;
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
                for (n, (id, title)) in self.recent.iter().take(jobs).enumerate() {
                    let row = &mut frame.rows[bottom + 1 + n];
                    row.x = x + MARGIN;
                    row.left = Line::new(Ink::Text, format!("F{}", n + 1))
                        .with(Ink::Muted, format!("   {id}   "))
                        .with(Ink::Text, title)
                        .clip(area - MARGIN * 2);
                }
            }
        } else {
            self.conversation(&mut frame, bottom - count);
        }
        for (n, text) in rows.iter().skip(first).take(count).enumerate() {
            let text = if self.editor.text().is_empty() {
                Line::new(Ink::Muted, self.placeholder())
            } else {
                Line::new(Ink::Text, text)
            };
            let mut line = Line::new(Ink::Accent, "( ");
            line.append(&text.band(area - 4));
            line.push(Ink::Accent, " )");
            let row = &mut frame.rows[bottom - count + n];
            row.x = x;
            row.left = line.band(area);
        }
        let status = &mut frame.rows[height - 1];
        status.x = MARGIN;
        status.left = self.status(frame.split - MARGIN * 2);
        if !self.in_files {
            frame.cursor = Some((x + 2 + column, bottom - count + cursor - first));
        }
        if panel {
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
        self.session.request_close(Some(id))
    }

    pub fn paste(&mut self, text: &str) {
        let editor = match self.session.question() {
            Some(question) => question.note(),
            None if !self.in_files => Some(&mut self.editor),
            None => None,
        };
        if let Some(editor) = editor {
            editor.insert(&text.replace("\r\n", "\n").replace('\r', "\n"));
        }
    }

    pub fn key(&mut self, key: KeyEvent, cols: usize, height: usize) -> Option<Request> {
        use KeyCode::*;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if let Some(question) = self.session.question() {
            let typing = matches!(key.code, Char(_)) && question.note().is_some();
            if !key.modifiers.is_empty() && !(typing && key.modifiers == KeyModifiers::SHIFT) {
                return None;
            }
            return self.session.answer(key.code);
        }
        if ctrl && key.code == Char('d') && self.session.run.is_none() {
            return self.session.stop_or_close();
        }
        let page = height.saturating_sub(3).max(1);
        if cols >= WIDE && !self.opening() && (self.in_files || matches!(key.code, Up | Down | Tab))
        {
            match key.code {
                Tab | Esc if self.in_files => self.in_files = false,
                Up | Down | Tab => {
                    if self.in_files && key.code != Tab {
                        self.files.select(if key.code == Up { -1 } else { 1 });
                    }
                    self.in_files = true;
                }
                Enter => self.files.open(),
                PageUp => self.files.scroll(-self.files.page_size(height)),
                PageDown => self.files.scroll(self.files.page_size(height)),
                _ => (),
            }
            return None;
        }
        match key.code {
            Char('o') if ctrl => self.session.log.toggle(),
            Char('j') if ctrl => self.editor.insert("\n"),
            Enter if key.modifiers.contains(KeyModifiers::SHIFT) => self.editor.insert("\n"),
            Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                self.editor.insert(&c.to_string())
            }
            Left => self.editor.left(),
            Right => self.editor.right(),
            Home => self.editor.home(),
            End => self.editor.end(),
            Delete => self.editor.delete(),
            Backspace => self.editor.backspace(),
            PageUp => self.session.log.scroll = self.session.log.scroll.saturating_add(page),
            PageDown => self.session.log.scroll = self.session.log.scroll.saturating_sub(page),
            F(n @ 1..=3) if self.opening() && self.editor.text().is_empty() => {
                return self.resume(self.recent.get(usize::from(n - 1))?.0.clone());
            }
            Enter => {
                let text = self.editor.text();
                let request = if let Some(id) = text.strip_prefix("/open ") {
                    self.resume(id.trim().to_owned())
                } else if matches!(text, "/stop" | "/close") {
                    if (text == "/stop") != self.session.run.is_some() {
                        self.session.log.notice(if text == "/stop" {
                            "Already idle."
                        } else {
                            "Stop work before closing."
                        });
                        return None;
                    }
                    self.session.stop_or_close()
                } else if matches!(
                    text.split_whitespace().next(),
                    Some("/plan" | "/skills" | "/skill" | "/map")
                ) || psys::lines::door(text, 1).is_some()
                {
                    let text = text.to_owned();
                    self.session.workflow(&text)
                } else if let Some(words) = text.strip_prefix("/interrupt ") {
                    self.session.submit(words, true)
                } else {
                    self.session.submit(text, false)
                };
                if request.is_some() {
                    self.editor.clear();
                }
                return request;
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
    use psys::protocol::{Event, QuestionReason, WorkMode};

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
        assert!(matches!(screen.session.close, Close::Confirmed(None)));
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
        assert!(!screen.status(120).text().contains("PLAN"));
        let mode = |mode| Event::Mode { id: 1, mode };
        screen.session.receive(mode(WorkMode::Plan)).unwrap();
        assert!(screen.status(120).text().contains("PLAN  current"));
        assert!(matches!(
            enter(&mut screen, "/plan off"),
            Some(Request::SetMode {
                mode: WorkMode::Default,
                ..
            })
        ));
        screen.session.receive(mode(WorkMode::Default)).unwrap();
        assert!(!screen.status(120).text().contains("PLAN"));

        assert!(matches!(
            enter(&mut screen, "/skill tdd"),
            Some(Request::UseSkill { skill, .. }) if skill == "tdd"
        ));
        assert!(enter(&mut screen, "/skill two names").is_none());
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
        screen.recent.push(("other".into(), String::new()));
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
        assert!(matches!(screen.session.close, Close::Confirmed(Some(id)) if id == "other"));
    }

    #[test]
    fn the_opening_is_centered_with_three_shortcuts_and_no_permanent_header() {
        let mut screen = Screen {
            recent: (1..=5)
                .map(|n| (format!("job{n}"), String::new()))
                .collect(),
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
        assert!(frame.rows[35].left.text().contains("model pending"));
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
            assert_eq!(frame.split, if cols >= 160 { 108 } else { cols });
            assert_eq!(frame.rows[0].right.is_empty(), cols < 160);
            assert!(frame.rows[12].left.tint);
            assert_eq!(frame.cursor, Some((2, 12)));
        }
    }

    #[test]
    fn the_name_stands_alone_and_centered_below_the_mark() {
        let title = Line::new(Ink::Mark, "PSYCHE SYSTEM");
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
            assert_eq!(name.x, (cols - 13) / 2);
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
            screen.session.usage = "model  42 tokens".into();
            screen.session.log.notice("\u{d55c}\u{ae00} e\u{301} 👩🏽‍💻");
            screen.editor.insert("\u{d55c}a");
            let panel = cols >= 160;
            let split = if panel { 108 } else { cols };
            let pad = |text: &str| format!("{text}{}", " ".repeat(split - width(text)));
            let field = " ".repeat(split - 7);
            let mut expected = [
                pad("  \u{d55c}\u{ae00} e\u{301} 👩🏽‍💻"),
                pad(""),
                pad(""),
                pad(""),
                format!("( \u{d55c}a{field} )"),
                pad("  /work   main  2 changed   model  42 tokens   job   / commands"),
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
                for key in [KeyCode::Down, KeyCode::Down, KeyCode::Enter] {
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
    fn long_mixed_text_stays_inside_the_conversation_at_every_width() {
        let words = "\u{d55c}\u{ae00}e\u{301}👩🏽‍💻 plain ".repeat(40);
        let answer = format!("{words}\n\n|\u{d55c}|B|\n|-|-|\n|{words}|x|\n\n```\n{words}\n```");
        for cols in WIDTHS.into_iter().chain([10, 20, 38, 60]) {
            for height in [3, 5, 14, 24, 60] {
                let mut screen = Screen {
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
                assert_eq!(frame.split, if cols >= 160 { 108 } else { cols });
                let (x, y) = frame.cursor.unwrap();
                assert!(frame.rows[y].left.tint && x < frame.split - 2);
                for line in frame.rows.iter().filter(|line| line.left.tint) {
                    assert_eq!(line.left.width(), frame.split, "{cols}x{height}");
                }
            }
        }
    }

    #[test]
    fn the_status_keeps_the_state_and_stop_hint_when_space_is_short() {
        let mut screen = Screen {
            folder: "/a/long/project/path".repeat(4),
            ..Screen::default()
        };
        screen.session.name = "job".into();
        screen.session.usage = "provider/a-long-model-name  1234567 tokens".into();
        for cols in 20..=200 {
            screen.session.run = Some("r".into());
            let working = screen.status(cols);
            assert!(
                working.text().ends_with("Working  ctrl+c stop"),
                "{cols}: {working:?}"
            );
            screen.session.stopping = Some(1);
            assert!(
                screen.status(cols).text().ends_with("Stopping..."),
                "{cols}"
            );
            screen.session.run = None;
            screen.session.stopping = None;
            let idle = screen.status(cols);
            let state = idle.text().trim_end_matches("   / commands");
            assert!(state.ends_with("job"), "{cols}");
        }
        screen.editor.insert("/");
        assert!(screen.status(80).text().contains("/open ID switch"));
        screen.editor.clear();
        assert!(screen.status(80).text().contains("1234567 tokens"));
        assert!(screen.status(120).text().contains("Git unavailable"));
    }
}
