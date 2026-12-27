// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Full-screen client for the sibling Psyche Core executable.
#![forbid(unsafe_code)]

mod answer;
mod approval;
mod editor;
mod files;
mod screen;
mod session;
mod transcript;

use approval::ReviewKeys;
use crossterm::{
    cursor::Show,
    event::{self, DisableBracketedPaste, EnableBracketedPaste, Event as Input, KeyEventKind},
    execute,
    style::ResetColor,
    terminal::{self, DisableLineWrap, EnableLineWrap, EnterAlternateScreen, LeaveAlternateScreen},
};
use files::Files;
use psyche_core::protocol::{Event, Request};
use screen::{Frame, Screen};
use session::Close;
use std::{
    env,
    io::{self, BufRead, BufReader, IsTerminal, Write},
    path::Path,
    process::{ChildStdin, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, TryRecvError, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

const HELP: &str = "Usage: psyche-terminal [--session ID]
Keep psyche and psyche-worker next to this executable.
Enter sends a message or queues a follow-up. Ctrl+J inserts a line.
Ctrl+C stops work, or closes an idle session. Ctrl+O expands work.
During review, Enter refuses. Press r to add a refusal reason.
F1-F3 open recent sessions. Use /open ID to switch when idle.";

struct Terminal;

impl Terminal {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            DisableLineWrap,
            EnableBracketedPaste
        )?;
        Ok(guard)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
        let _ = execute!(
            io::stdout(),
            ResetColor,
            DisableBracketedPaste,
            EnableLineWrap,
            Show,
            LeaveAlternateScreen
        );
    }
}

fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn recent(core: &Path) -> Vec<(String, String)> {
    let Ok(output) = Command::new(core)
        .arg("sessions")
        .stdin(Stdio::null())
        .output()
    else {
        return vec![];
    };
    if !output.status.success() {
        return vec![];
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .skip(1)
        .filter_map(|row| {
            let [_, id, title, _, _, state] = row.split('\t').collect::<Vec<_>>()[..] else {
                return None;
            };
            (state != "damaged" && valid_id(id)).then(|| (id.to_owned(), title.to_owned()))
        })
        .take(3)
        .collect()
}

fn send(input: &mut ChildStdin, request: Request) -> io::Result<()> {
    serde_json::to_writer(&mut *input, &request)?;
    input.write_all(b"\n")?;
    input.flush()
}

fn events(output: impl io::Read + Send + 'static) -> Receiver<io::Result<Event>> {
    let (tx, rx) = mpsc::sync_channel(512);
    thread::spawn(move || {
        for line in BufReader::new(output).split(b'\n') {
            let event = line.and_then(|bytes| {
                serde_json::from_slice(&bytes)
                    .map_err(|_| io::Error::other("Invalid event from Psyche Core."))
            });
            if tx.send(event).is_err() {
                break;
            }
        }
    });
    rx
}

enum Keyboard {
    Input(Input, Instant),
    Idle(Instant),
}

fn read_keyboard() -> io::Result<Keyboard> {
    // A slow screen must drain earlier keys before it can observe a quiet interval.
    let start = Instant::now();
    if event::poll(Duration::from_millis(12))? {
        Ok(Keyboard::Input(event::read()?, Instant::now()))
    } else {
        Ok(Keyboard::Idle(start))
    }
}

// The terminal reader can stay inside read() after a PTY disconnects.
// Keep one reader across sessions so the main loop can still stop the core.
fn keyboard() -> Receiver<io::Result<Keyboard>> {
    let (tx, rx) = mpsc::sync_channel(128);
    thread::spawn(move || {
        loop {
            let key = read_keyboard();
            // Idle notifications must never stall the reader ahead of real input.
            if matches!(key, Ok(Keyboard::Idle(_))) {
                match tx.try_send(key) {
                    Err(TrySendError::Disconnected(_)) => break,
                    _ => continue,
                }
            }
            let failed = key.is_err();
            if tx.send(key).is_err() || failed {
                break;
            }
        }
    });
    rx
}

fn terminal_disconnected() -> io::Result<bool> {
    let stdin = io::stdin();
    #[cfg(unix)]
    {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};

        // On macOS a hung-up PTY still passes is_terminal(). Request readability
        // to surface HUP without consuming input reserved for Crossterm.
        let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
        rustix::io::retry_on_intr(|| poll(&mut fds, Some(&Timespec::default())))?;
        if fds[0].revents().intersects(PollFlags::HUP | PollFlags::ERR) {
            return Ok(true);
        }
    }
    // macOS can report POLLNVAL even for a live /dev/tty.
    Ok(!stdin.is_terminal())
}

fn drive(
    app: &mut Screen,
    input: &mut ChildStdin,
    rx: Receiver<io::Result<Event>>,
    keys: &Receiver<io::Result<Keyboard>>,
    quit: &AtomicBool,
) -> io::Result<Option<String>> {
    let (tx, scans) = mpsc::channel();
    let mut scanning = false;
    app.session.refresh = true;
    let mut previous = Frame::default();
    let mut dirty = true;
    let mut review_keys = ReviewKeys::Repainting;
    let (w, h) = terminal::size()?;
    let (mut cols, mut height) = (usize::from(w), usize::from(h));
    loop {
        // Bound each batch so a continuously streaming core never starves input.
        for _ in 0..256 {
            let event = match rx.try_recv() {
                Ok(event) => event?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    return Err(io::Error::other(
                        "Psyche Core disconnected. Check the installation and gateway settings.",
                    ));
                }
            };
            if let Some(request) = app.session.receive(event)? {
                send(input, request)?;
            }
            if let Close::Confirmed(next) = &mut app.session.close {
                return Ok(next.take());
            }
            dirty = true;
        }
        if quit.load(Ordering::Relaxed) || terminal_disconnected()? {
            if let Some(request) = app.session.stop_or_close() {
                send(input, request)?;
            }
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Interrupted. Check the session before retrying.",
            ));
        }
        if let Ok(files) = scans.try_recv() {
            app.files = files;
            scanning = false;
            dirty = true;
        }
        if app.session.refresh && !scanning {
            app.session.refresh = false;
            scanning = true;
            let tx = tx.clone();
            thread::spawn(move || {
                let _ = tx.send(Files::scan(Path::new(".")));
            });
        }
        if dirty {
            let fresh = app
                .session
                .question()
                .is_some_and(|q| q.fresh(cols, height));
            let mut frame = app.frame(cols, height);
            let asking = app.session.question().is_some();
            if asking && (fresh || matches!(review_keys, ReviewKeys::WaitingUntil(_))) {
                frame.hold_keys();
            }
            frame.draw(&previous, &mut io::stdout())?;
            if asking {
                review_keys.painted(fresh, Instant::now());
            }
            previous = frame;
            dirty = false;
        }
        let mut timeout = Duration::from_millis(12);
        for _ in 0..128 {
            let message = match keys.recv_timeout(timeout) {
                Ok(message) => message?,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("Terminal input disconnected."));
                }
            };
            timeout = Duration::ZERO;
            let (event, read_at) = match message {
                Keyboard::Input(event, read_at) => (event, read_at),
                Keyboard::Idle(start) => {
                    if review_keys.idle(start) {
                        dirty = true;
                        break;
                    }
                    continue;
                }
            };
            dirty = true;
            let asking = app.session.question().is_some();
            match event {
                Input::Resize(w, h) => {
                    (cols, height) = (usize::from(w), usize::from(h));
                    break;
                }
                Input::Key(key)
                    if key.kind == KeyEventKind::Press
                        && key.code == event::KeyCode::Char('c')
                        && key.modifiers.contains(event::KeyModifiers::CONTROL) =>
                {
                    if let Some(request) = app.session.stop_or_close() {
                        send(input, request)?;
                    }
                    break;
                }
                _ if asking && !review_keys.accepts(read_at) => (),
                Input::Paste(text) if asking => {
                    if let Some(editor) = app.session.question().and_then(|q| q.note()) {
                        editor.insert(&text);
                    }
                }
                Input::Paste(text) if !app.in_files => {
                    app.editor
                        .insert(&text.replace("\r\n", "\n").replace('\r', "\n"));
                }
                Input::Key(key)
                    if key.kind == KeyEventKind::Press
                        || (!asking && key.kind == KeyEventKind::Repeat) =>
                {
                    if let Some(request) = app.key(key, cols, height) {
                        send(input, request)?;
                        break;
                    }
                    if asking {
                        break;
                    }
                }
                _ => (),
            }
        }
    }
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let mut session = match args.as_slice() {
        [] => None,
        [flag, id] if flag == "--session" && valid_id(id) => Some(id.clone()),
        [flag] if flag == "-h" || flag == "--help" => {
            println!("{HELP}");
            return Ok(());
        }
        _ => return Err(io::Error::other(HELP)),
    };
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::other(
            "Run psyche-terminal in an interactive terminal.",
        ));
    }
    let quit = Arc::new(AtomicBool::new(false));
    for signal in [
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
        signal_hook::consts::SIGINT,
    ] {
        signal_hook::flag::register(signal, quit.clone())?;
    }
    let core = env::current_exe()?.with_file_name("psyche");
    let keys = std::cell::LazyCell::new(keyboard);
    loop {
        let mut app = Screen {
            folder: env::current_dir()?.display().to_string(),
            recent: recent(&core),
            ..Screen::default()
        };
        let mut command = Command::new(&core);
        command.arg("rpc");
        if let Some(id) = &session {
            command.args(["--session", id]);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut input = child.stdin.take().unwrap();
        let rx = events(child.stdout.take().unwrap());
        let result = {
            let _guard = Terminal::enter()?;
            drive(&mut app, &mut input, rx, &keys, &quit)
        };
        drop(input);
        session = result?;
        child.wait()?;
        if session.is_none() {
            return Ok(());
        }
    }
}
