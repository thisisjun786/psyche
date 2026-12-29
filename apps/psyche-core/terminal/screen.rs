// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use crate::{
    editor::{Editor, clip, width},
    files::Files,
    session::Session,
};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{KeyCode, KeyEvent, KeyModifiers},
    queue,
    style::{Color, Print, ResetColor, SetBackgroundColor, SetForegroundColor},
    terminal::{Clear, ClearType},
};
use psyche_core::protocol::Request;
use std::{
    env,
    io::{self, Write},
};

const WIDE: usize = 160;
const LARGE: &[&str] = &[
    r"       .-~~~~-.             .-~~~~-.       ",
    r"     .'  .--.  '.   \ /   .'  .--.  '.     ",
    r"    /   (    )   '.  V  .'   (    )   \    ",
    r"    \    '--'  .   \ | /   .  '--'    /    ",
    r"     '._    .    '-.\|/.-'    .    _.'     ",
    r"        >-----------(*)-----------<        ",
    r"      .'    .--.  .'/|\'.  .--.    '.      ",
    r"     (     (    )/ / | \ \(    )     )     ",
    r"      '._   '--'  /  '  \  '--'   _.'      ",
    r"         '------'         '------'         ",
];
const SMALL: &[&str] = &[
    r" .--.  \ /  .--. ",
    r"(  o '. V .' o  )",
    r" '----->|<-----' ",
    r" ( .-' /|\ '-. ) ",
    r"  '--'  '  '--'  ",
];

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
struct Line {
    left: String,
    right: String,
    x: usize,
    input: bool,
}

#[derive(Default)]
pub struct Frame {
    lines: Vec<Line>,
    split: usize,
    cursor: Option<(usize, usize)>,
}

fn tint() -> Option<(Color, Color)> {
    if env::var_os("NO_COLOR").is_some() {
        return None;
    }
    let colors = env::var("COLORFGBG").ok()?;
    let bg = colors.rsplit(';').next()?.parse::<u8>().ok()?;
    match bg {
        0 | 8 => Some((Color::AnsiValue(17), Color::AnsiValue(231))),
        7 | 15 => Some((Color::AnsiValue(189), Color::AnsiValue(16))),
        _ => None,
    }
}

impl Frame {
    pub fn hold_keys(&mut self) {
        let height = self.lines.len();
        if height >= 4 && self.split >= 38 {
            self.lines[height - 2].left = "Waiting for keys to be released...".into();
        }
    }

    pub fn draw(&self, previous: &Frame, out: &mut impl Write) -> io::Result<()> {
        let mut bytes = Vec::new();
        queue!(bytes, Hide)?;
        let redraw = self.split != previous.split || self.lines.len() != previous.lines.len();
        if redraw {
            queue!(bytes, Clear(ClearType::All))?;
        }
        let colors = tint();
        for (y, line) in self.lines.iter().enumerate() {
            if !redraw && previous.lines.get(y) == Some(line) {
                continue;
            }
            queue!(
                bytes,
                MoveTo(0, y as u16),
                Clear(ClearType::CurrentLine),
                MoveTo(line.x as u16, y as u16)
            )?;
            if let Some((bg, fg)) = colors.filter(|_| line.input) {
                queue!(
                    bytes,
                    SetBackgroundColor(bg),
                    SetForegroundColor(fg),
                    Print(&line.left),
                    ResetColor
                )?;
            } else {
                queue!(bytes, Print(&line.left))?;
            }
            if !line.right.is_empty() {
                queue!(
                    bytes,
                    MoveTo(self.split as u16, y as u16),
                    Print(&line.right)
                )?;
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

    fn status(&self, cols: usize) -> String {
        let s = &self.session;
        let state = if s.stopping.is_some() {
            "Stopping..."
        } else if s.waiting() {
            "Waiting..."
        } else if s.run.is_some() {
            "Working  Ctrl+C stop"
        } else {
            &clip(&s.name, cols / 2)
        };
        let state = &if s.planning {
            format!("PLAN  {state}")
        } else {
            state.to_owned()
        };
        let usage = if s.usage.is_empty() {
            "model pending  -- tokens"
        } else {
            &s.usage
        };
        // The state and stop hint matter most. In a narrow window the path
        // shrinks first, then Git and usage give way.
        let mut info = state.to_owned();
        for part in [usage, &clip(&self.files.summary(), cols / 3)] {
            if width(part) + width(&info) + 3 <= cols {
                info = format!("{part}   {info}");
            }
        }
        let path = clip(&self.folder, cols.saturating_sub(width(&info) + 3));
        if !path.is_empty() {
            info = format!("{path}   {info}");
        }
        clip(&info, cols)
    }

    pub fn frame(&mut self, cols: usize, height: usize) -> Frame {
        let mut frame = Frame {
            split: cols,
            ..Frame::default()
        };
        frame.lines.resize_with(height, Line::default);
        if let Some(question) = self.session.question() {
            for (line, row) in frame.lines.iter_mut().zip(question.rows(cols, height)) {
                line.left = clip(&row, cols);
            }
            frame.cursor = question.cursor;
            return frame;
        }
        if height < 3 || cols < 10 {
            if let Some(row) = frame.lines.first_mut() {
                row.left = clip("Enlarge window", cols);
            }
            return frame;
        }
        let opening = self.opening();
        let panel = !opening && cols >= WIDE;
        if !panel {
            self.in_files = false;
        }
        frame.split = if panel { 108 } else { cols };
        let area = if opening { cols.min(100) } else { frame.split };
        let x = (frame.split - area) / 2;
        let (rows, cursor, column) = self.editor.layout(area - 4);
        let count = rows.len().min(height - 2);
        let first = (cursor + 1).saturating_sub(count);
        let mut bottom = height - 1;
        if opening {
            let logo = if cols >= 100 && height >= 22 {
                LARGE
            } else {
                SMALL
            };
            let jobs = self.recent.len().min(3);
            let total = logo.len() + 4 + jobs + count;
            if height >= total && cols >= 18 {
                let top = (height - total) / 2;
                for (row, text) in logo.iter().enumerate() {
                    frame.lines[top + row].left = text.to_string();
                    frame.lines[top + row].x = (cols - text.len()) / 2;
                }
                bottom = top + logo.len() + 1 + count;
                for (n, (id, title)) in self.recent.iter().take(jobs).enumerate() {
                    let row = &mut frame.lines[bottom + 2 + n];
                    row.x = x;
                    row.left = clip(&format!("F{}   {id}   {title}", n + 1), area);
                }
            }
        } else {
            let view = self.session.log.view(area - 2, bottom - count);
            for (line, text) in frame.lines.iter_mut().zip(view) {
                line.x = 1;
                line.left = clip(&text, area - 2);
            }
        }
        for (n, text) in rows.iter().skip(first).take(count).enumerate() {
            let line = &mut frame.lines[bottom - count + n];
            line.input = true;
            line.x = x;
            line.left = format!(
                "[ {text}{} ]",
                " ".repeat((area - 4).saturating_sub(width(text)))
            );
        }
        frame.lines[bottom].left = self.status(area);
        frame.lines[bottom].x = x;
        if !self.in_files {
            frame.cursor = Some((x + 2 + column, bottom - count + cursor - first));
        }
        if panel {
            let room = cols - frame.split - 3;
            let side = self.files.rows(room, height);
            for (n, line) in frame.lines.iter_mut().enumerate() {
                let text = side.get(n).map(String::as_str).unwrap_or_default();
                let mark = if self.in_files && n == 0 { ">" } else { "|" };
                line.right = format!("{mark}  {text}");
            }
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
                ) || psyche_core::lines::door(text, 1).is_some()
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
    use crate::session::Close;
    use psyche_core::protocol::{Event, QuestionReason, WorkMode};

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
        assert!(!screen.status(120).contains("PLAN"));
        let mode = |mode| Event::Mode { id: 1, mode };
        screen.session.receive(mode(WorkMode::Plan)).unwrap();
        assert!(screen.status(120).contains("PLAN  current"));
        assert!(matches!(
            enter(&mut screen, "/plan off"),
            Some(Request::SetMode {
                mode: WorkMode::Default,
                ..
            })
        ));
        screen.session.receive(mode(WorkMode::Default)).unwrap();
        assert!(!screen.status(120).contains("PLAN"));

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
        let field = frame.lines.iter().find(|line| line.input).unwrap();
        assert_eq!(field.x, 40);
        assert_eq!(width(&field.left), 100);
        assert!(frame.lines.iter().any(|line| line.left.contains("(*)")));
        assert_eq!(
            frame
                .lines
                .iter()
                .filter(|line| line.left.contains("job"))
                .count(),
            3
        );
        screen.session.log.notice("First");
        for cols in 120..=165 {
            let frame = screen.frame(cols, 14);
            assert_eq!(frame.lines[0].left, "First");
            assert_eq!(frame.split, if cols >= 160 { 108 } else { cols });
            assert_eq!(frame.lines[0].right.is_empty(), cols < 160);
            assert!(frame.lines[12].input);
            assert_eq!(frame.cursor, Some((2, 12)));
        }
    }

    #[test]
    fn composer_grows_upward_and_shrinks_on_submit_in_a_short_window() {
        let mut screen = Screen::default();
        screen.session.name = "test".into();
        screen.session.log.notice("Hello");
        screen.editor.insert("0123456789\nabcdef");
        let frame = screen.frame(12, 5);
        assert_eq!(frame.lines[1].left, "[ 01234567 ]");
        assert_eq!(frame.lines[3].left, "[ abcdef   ]");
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
            frame.lines[1..5]
                .iter()
                .map(|line| line.left.as_str())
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
                .lines
                .iter()
                .all(|l| !l.left.contains(char::is_control))
        );
        assert!(frame.lines[0].left.contains("repeat"));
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
                    .lines
                    .into_iter()
                    .map(|line| line.right),
            );
            screen.key(KeyCode::PageDown.into(), 160, 13);
        }
        for line in text.lines() {
            assert!(
                viewed.iter().any(|row| row.ends_with(line)),
                "missing {line}"
            );
        }
    }

    const WIDTHS: [usize; 7] = [80, 120, 121, 140, 159, 160, 200];

    /// The cells a terminal would show, so a misplaced wide character fails here.
    fn painted(frame: &Frame, cols: usize) -> Vec<String> {
        let row = |line: &Line| {
            let left = format!("{}{}", " ".repeat(line.x), line.left);
            assert!(width(&left) <= frame.split, "{cols}: {left}");
            if line.right.is_empty() {
                return left;
            }
            let gap = " ".repeat(frame.split - width(&left));
            let row = format!("{left}{gap}{}", line.right);
            assert!(width(&row) <= cols, "{cols}: {row}");
            row.trim_end().to_owned()
        };
        frame.lines.iter().map(row).collect()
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
                pad(" \u{d55c}\u{ae00} e\u{301} 👩🏽‍💻"),
                pad(""),
                pad(""),
                pad(""),
                format!("[ \u{d55c}a{field} ]"),
                pad("/work   main  2 changed   model  42 tokens   job"),
            ];
            if panel {
                let side = [
                    ">  Changed files  Up/Down",
                    "|    ?? a.rs",
                    "|  > ?? \u{ae00}.rs",
                    "|  -- \u{ae00}.rs --",
                    "|  // \u{d55c}\u{ae00}",
                    "|",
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
                    .message(psyche_core::protocol::Role::Assistant, answer.clone());
                screen.editor.insert(&words);
                let frame = screen.frame(cols, height);
                let rows = painted(&frame, cols);
                let text = rows.join("\n").to_lowercase();
                assert!(!text.contains("localix"));
                assert!(!text.replace('\n', "").contains(char::is_control));
                assert_eq!(frame.split, if cols >= 160 { 108 } else { cols });
                let (x, y) = frame.cursor.unwrap();
                assert!(frame.lines[y].input && x < frame.split - 2);
                for line in frame.lines.iter().filter(|line| line.input) {
                    assert_eq!(width(&line.left), frame.split, "{cols}x{height}");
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
                working.ends_with("Working  Ctrl+C stop"),
                "{cols}: {working}"
            );
            screen.session.stopping = Some(1);
            assert!(screen.status(cols).ends_with("Stopping..."), "{cols}");
            screen.session.run = None;
            screen.session.stopping = None;
            assert!(screen.status(cols).ends_with("job"), "{cols}");
        }
        assert!(screen.status(80).contains("1234567 tokens"));
        assert!(screen.status(120).contains("Git unavailable"));
    }
}
