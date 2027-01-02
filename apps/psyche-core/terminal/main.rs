// SPDX-License-Identifier: AGPL-3.0-only
//! Full-screen client for the sibling Psyche Core executable.
#![forbid(unsafe_code)]

mod accounts;
mod activity;
mod answer;
mod approval;
mod clipboard;
mod commands;
mod editor;
mod files;
mod history;
mod keys;
mod markdown;
mod menu;
mod panel;
mod picker;
mod screen;
mod selection;
mod session;
mod sessions;
mod style;
mod transcript;

use accounts::Login;
use approval::ReviewKeys;
use crossterm::{
    cursor::Show,
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event as Input, KeyEventKind, KeyboardEnhancementFlags, MouseButton, MouseEventKind,
        PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    style::ResetColor,
    terminal::{self, DisableLineWrap, EnableLineWrap, EnterAlternateScreen, LeaveAlternateScreen},
};
use editor::Editor;
use files::Files;
use history::History;
use psys::protocol::{Event, Request};
use screen::{Finished, Frame, Job, Screen};
use session::{Close, Next};
use std::{
    collections::VecDeque,
    env,
    fs::File,
    io::{self, BufRead, BufReader, IsTerminal, Read, Seek, Write},
    path::Path,
    process::{Child, ChildStdin, Command, ExitCode, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, TryRecvError, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};
use style::Theme;

/// Whether the board shows the background engines before anybody asks. Turn it
/// off for a release. `/debug` changes it while the program runs.
const DEFAULT_DEBUG: bool = true;

const HELP: &str = "Usage: psyche-terminal [--session ID]
Starts a new conversation, or opens the one with this ID.
Keep psyche and psyche-worker next to this executable.
Enter sends a message, or redirects the work that is going on. /follow TEXT
queues one for afterwards. Shift+Enter, Option+Enter or Ctrl+J inserts a line.
Ctrl+C stops work, closes a menu or clears the input. On an empty input, press it
twice to leave. Up and Down bring back earlier input.
Alt+, and Alt+. change how long the next answers are thought about.
Ctrl+O shows the steps of the work.
The mouse wheel scrolls what is under the pointer. End on an empty input jumps to
the latest message. Drag over the conversation to select text. Letting go copies it.
Hold Shift in Ghostty and Warp, Option in iTerm2 or Fn in Terminal.app to let the
terminal select instead. /copy copies the last answer, and /copy code its code.
Drag the line beside the board to change its width.
Type / to choose a command, or /help to list every command and key.
/new starts over, /resume opens an earlier conversation and /exit leaves.
During review, Enter refuses. Press r to add a refusal reason.
F1-F3 open recent sessions from the start screen.";

/// Tell apart keys that older terminals send alike, and name both letters of a
/// shifted key. Never ask for releases: each one would look like another key.
const KEYBOARD: KeyboardEnhancementFlags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
    .union(KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS);

struct Terminal;

impl Terminal {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            DisableLineWrap,
            EnableBracketedPaste,
            EnableMouseCapture,
            // Each screen of a terminal keeps its own flags, so this one comes
            // after entering it and leaves before it.
            PushKeyboardEnhancementFlags(KEYBOARD)
        )?;
        Ok(guard)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
        if Theme::from_env().is_some() {
            let _ = execute!(io::stdout(), ResetColor);
        }
        let _ = execute!(
            io::stdout(),
            PopKeyboardEnhancementFlags,
            DisableMouseCapture,
            DisableBracketedPaste,
            EnableLineWrap,
            Show,
            LeaveAlternateScreen
        );
    }
}

/// The folder as a person writes it, with `~` for the home folder.
fn short_path(path: &Path, home: Option<&Path>) -> String {
    let home = home.filter(|home| home.parent().is_some());
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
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

/// Whether the wheel turned, and then whether it turned up.
fn notch(kind: MouseEventKind) -> Option<bool> {
    match kind {
        MouseEventKind::ScrollUp => Some(true),
        MouseEventKind::ScrollDown => Some(false),
        _ => None,
    }
}

/// Whether the pointer pressed, moved with or released the left button.
fn held(kind: MouseEventKind) -> bool {
    use MouseEventKind::{Down, Drag, Up};
    matches!(
        kind,
        Down(MouseButton::Left) | Drag(MouseButton::Left) | Up(MouseButton::Left)
    )
}

fn read_keyboard() -> io::Result<Keyboard> {
    // A slow screen must drain earlier keys before it can observe a quiet interval.
    const QUIET: Duration = Duration::from_millis(12);
    let start = Instant::now();
    while event::poll(QUIET.saturating_sub(start.elapsed()))? {
        let input = event::read()?;
        // A moving pointer is no input. It must not make a held key look active.
        let moved = |kind: MouseEventKind| notch(kind).is_none() && !held(kind);
        if !matches!(&input, Input::Mouse(mouse) if moved(mouse.kind)) {
            return Ok(Keyboard::Input(input, Instant::now()));
        }
        if start.elapsed() >= QUIET {
            break;
        }
    }
    Ok(Keyboard::Idle(start))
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

/// Wait until the terminal takes more output. A terminal that stands still shows
/// nothing, so no key that is pressed meanwhile can answer what comes next.
fn wait_for_room() -> io::Result<()> {
    #[cfg(unix)]
    {
        use rustix::event::{PollFd, PollFlags, poll};

        let stdout = io::stdout();
        let mut fds = [PollFd::new(&stdout, PollFlags::OUT)];
        rustix::io::retry_on_intr(|| poll(&mut fds, None))?;
    }
    Ok(())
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
    core: &Path,
) -> io::Result<Next> {
    let (done, finished) = mpsc::channel();
    let (tx, scans) = mpsc::channel();
    let mut scanning = false;
    // Leaving this conversation ends a sign-in that still waits.
    let mut login: Option<Login> = None;
    app.session.refresh = true;
    let theme = Theme::from_env();
    let mut previous = Frame::default();
    let mut dirty = true;
    let mut review_keys = ReviewKeys::Repainting;
    let (w, h) = terminal::size()?;
    let (mut cols, mut height) = (usize::from(w), usize::from(h));
    let opened = Instant::now();
    let mut beat = 0;
    loop {
        app.session.now = opened.elapsed();
        let next = app.session.now.as_millis() / activity::BEAT.as_millis();
        // Only the clocks and dots of running work change by themselves.
        if beat != next && app.session.work.is_some() && app.session.question().is_none() {
            dirty = true;
        }
        beat = next;
        dirty |= app.tick();
        // Bound each batch so a continuously streaming core never starves input.
        for _ in 0..256 {
            let event = match rx.try_recv() {
                Ok(event) => event?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
            };
            if let Some(request) = app.session.receive(event)? {
                send(input, request)?;
            }
            if let Close::Confirmed(next) = &mut app.session.close {
                return Ok(next.clone());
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
            app.files.refresh(files);
            scanning = false;
            dirty = true;
        }
        while let Ok(work) = finished.try_recv() {
            if let Finished::Copied(clipboard::Copied::Ask(text)) = &work {
                clipboard::ask(text, &mut io::stdout())?;
            }
            if let Some(request) = app.finished(work) {
                send(input, request)?;
            }
            dirty = true;
        }
        let before = app.held.len();
        if let Some(request) = app.release() {
            send(input, request)?;
        }
        dirty |= app.held.len() != before;
        if let Some(request) = app.session.upkeep(app.debug) {
            send(input, request)?;
        }
        while let Some(step) = login.as_mut().and_then(Login::poll) {
            if let Some(ended) = app.login(step) {
                login = None;
                app.session.log.notice(ended);
            }
            dirty = true;
        }
        if let Some(text) = app.copies.take() {
            let done = done.clone();
            thread::spawn(move || {
                let copied = clipboard::copy(text, &clipboard::here());
                let _ = done.send(Finished::Copied(copied));
            });
        }
        match app.job.take() {
            Some(Job::Login { provider, account }) => {
                // A new attempt ends the one before it.
                login = None;
                match Login::start(core, provider, account.as_deref()) {
                    Ok(started) => login = Some(started),
                    Err(error) => app.session.log.failure(error.to_string()),
                }
                dirty = true;
            }
            Some(job) => {
                if let Job::Account(args) = &job
                    && login.take_if(|login| login.undone_by(args)).is_some()
                {
                    app.session
                        .log
                        .notice("The sign-in that was waiting has ended.");
                }
                start(job, core, &app.session.name, done.clone());
            }
            None => (),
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
            let draw = || frame.draw(&previous, theme, &mut io::stdout());
            if asking {
                let ready = !fresh && matches!(review_keys, ReviewKeys::Repainting);
                if ready {
                    wait_for_room()?;
                }
                review_keys.paint(fresh, draw)?;
            } else {
                draw()?;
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
            let event = match event {
                Input::Key(key) => match crate::keys::normalize(key) {
                    Some(key) => Input::Key(key),
                    None => continue,
                },
                event => event,
            };
            dirty = true;
            let asking = app.session.question().is_some();
            match event {
                Input::Resize(w, h) => {
                    (cols, height) = (usize::from(w), usize::from(h));
                    // The terminal may have cut or moved rows that look unchanged here.
                    previous = Frame::default();
                    break;
                }
                Input::Key(key)
                    if key.kind == KeyEventKind::Press
                        && key.code == event::KeyCode::Char('c')
                        && key.modifiers == event::KeyModifiers::CONTROL =>
                {
                    if let Some(request) = app.interrupt() {
                        send(input, request)?;
                    }
                    break;
                }
                // Words can be marked and the divider moves whether or not a question holds the keys.
                Input::Mouse(mouse) if held(mouse.kind) => {
                    let (column, row) = (usize::from(mouse.column), usize::from(mouse.row));
                    let press = matches!(mouse.kind, MouseEventKind::Down(_));
                    if !app.drag(mouse.kind, column, row) {
                        if press {
                            app.click(column, row);
                        }
                        app.select(mouse.kind, column, row);
                    }
                }
                _ if asking && !review_keys.accepts(read_at) => (),
                Input::Mouse(mouse) => {
                    let (column, row) = (usize::from(mouse.column), usize::from(mouse.row));
                    if let Some(up) = notch(mouse.kind) {
                        app.wheel(column, row, up);
                    }
                }
                Input::Paste(text) => app.paste(&text),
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

/// Ask the core about recorded sessions without holding up the screen.
fn start(job: Job, core: &Path, session: &str, done: mpsc::Sender<Finished>) {
    let (core, session) = (core.to_owned(), session.to_owned());
    thread::spawn(move || {
        let _ = done.send(match job {
            Job::Sessions { print } => {
                Finished::Sessions(sessions::load(&core, Path::new(".")), print)
            }
            Job::Cache => Finished::Sheet(sessions::cache(&core, &session)),
            Job::Accounts { active } => {
                let mut args = vec!["accounts".to_owned()];
                args.extend(
                    active
                        .into_iter()
                        .flat_map(|name| ["--active".into(), name]),
                );
                Finished::Sheet(accounts::ask(&core, &args).map(|s| accounts::sheet(&s)))
            }
            Job::Account(args) => Finished::Said(accounts::ask(&core, &args)),
            // The main loop keeps this one.
            Job::Login { .. } => return,
        });
    });
}

/// Why a core that never greeted us gave up. It explains itself on stderr.
fn failure(mut stderr: File) -> String {
    let mut text = Vec::new();
    let read = stderr.rewind().and_then(|()| stderr.read_to_end(&mut text));
    match read {
        Ok(_) => sessions::cause(&String::from_utf8_lossy(&text)),
        Err(error) => error.to_string(),
    }
}

/// Why a core that had greeted us is gone: what it last reported, then the end
/// of its stderr. A crash can take several lines to explain itself.
fn lost(child: &mut Child, mut stderr: File, reported: Option<String>) -> String {
    const LINES: usize = 6;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut ended = child.try_wait();
    while matches!(ended, Ok(None)) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
        ended = child.try_wait();
    }
    let mut text = Vec::new();
    let _ = stderr.rewind().and_then(|()| stderr.read_to_end(&mut text));
    let text = String::from_utf8_lossy(&text);
    let lines: Vec<_> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let last = lines[lines.len().saturating_sub(LINES)..].join("\n");
    let parts: Vec<_> = reported
        .into_iter()
        .chain((!last.is_empty()).then_some(last))
        .collect();
    let status = match ended {
        Ok(Some(status)) => format!(" ({status})"),
        _ => String::new(),
    };
    if parts.is_empty() {
        return format!(
            "Psyche Core stopped{status} and gave no reason. Check the installation and gateway settings."
        );
    }
    format!("Psyche Core stopped{status}.\n{}", parts.join("\n"))
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr(), "{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> io::Result<()> {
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
    // One screen for every conversation, so a switch never shows the shell.
    let mut screen = None;
    let mut news: Option<Result<String, String>> = None;
    let mut switched = false;
    let mut debug = DEFAULT_DEBUG;
    let mut sidebar = None;
    // What was written for the conversation that opens next.
    let mut draft = (VecDeque::new(), Editor::default());
    let mut history = History::default();
    let last = loop {
        let mut app = Screen {
            folder: short_path(&env::current_dir()?, env::home_dir().as_deref()),
            debug,
            sidebar,
            held: draft.0,
            editor: draft.1,
            recent: sessions::load(&core, Path::new(".")).unwrap_or_default(),
            ..Screen::default()
        };
        app.session.history = history;
        match news.take() {
            Some(Ok(text)) => app.session.log.notice(text),
            Some(Err(cause)) => app.session.log.failure(cause),
            None => (),
        }
        let mut command = Command::new(&core);
        command.args(["rpc", "--interactive"]);
        if let Some(id) = &session {
            command.args(["--session", id]);
        }
        let stderr = tempfile::tempfile()?;
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr.try_clone()?)
            .spawn()?;
        let mut input = child.stdin.take().unwrap();
        let rx = events(child.stdout.take().unwrap());
        if screen.is_none() {
            screen = Some(Terminal::enter()?);
        }
        let result = drive(&mut app, &mut input, rx, &keys, &quit, &core);
        drop(input);
        debug = app.debug;
        sidebar = app.sidebar;
        history = std::mem::take(&mut app.session.history);
        let name = std::mem::take(&mut app.session.name);
        let fatal = app.session.fatal.take();
        let next = match result {
            Ok(next) => next,
            Err(error) if name.is_empty() && error.kind() != io::ErrorKind::Interrupted => {
                child.wait()?;
                let cause = failure(stderr);
                // After a switch a new conversation can still open.
                let Some(id) = session.take().filter(|_| switched) else {
                    return Err(io::Error::other(cause));
                };
                news = Some(Err(format!("Cannot open {id}: {cause}")));
                // It was meant for the other conversation, so only show it.
                draft = (VecDeque::new(), app.draft());
                switched = false;
                continue;
            }
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
                return Err(io::Error::other(lost(&mut child, stderr, fatal)));
            }
            Err(error) => return Err(error),
        };
        child.wait()?;
        switched = true;
        let spoken = app.session.spoken;
        draft = (app.held, app.editor);
        session = match next {
            Next::Exit => break spoken.then_some(name),
            Next::New => None,
            Next::Open(id) => Some(id),
            Next::Fork(to) => Some(match sessions::fork(&core, &name, to) {
                Ok(copy) => {
                    news = Some(Ok(format!(
                        "This is a copy of {name}, which stays as it was."
                    )));
                    copy
                }
                Err(cause) => {
                    news = Some(Err(format!("Cannot copy this conversation: {cause}")));
                    name
                }
            }),
        };
    };
    drop(screen);
    if let Some(id) = last {
        println!("Continue this conversation with: psyche resume {id}");
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn after(script: &str, reported: Option<&str>) -> String {
        let stderr = tempfile::tempfile().unwrap();
        let mut child = Command::new("sh")
            .args(["-c", script])
            .stderr(stderr.try_clone().unwrap())
            .spawn()
            .unwrap();
        lost(&mut child, stderr, reported.map(Into::into))
    }

    #[test]
    fn a_lost_core_is_explained_by_its_report_and_its_stderr() {
        let crash = after(
            "echo 'thread main panicked at plum.rs:7' >&2; echo 'out of plums' >&2; exit 101",
            None,
        );
        assert!(crash.contains("101") && crash.contains("plum.rs:7"));
        assert!(crash.ends_with("out of plums"), "{crash}");
        let told = after("exit 1", Some("Run stopped. Moirai is unavailable."));
        assert!(told.ends_with("Moirai is unavailable."), "{told}");
        assert!(after("exit 1", None).contains("gave no reason"));
    }
}
