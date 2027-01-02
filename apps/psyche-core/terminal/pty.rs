// SPDX-License-Identifier: AGPL-3.0-only
//! Exercise the installed binary layout over a PTY using a scripted gateway or core.
#![cfg(any(target_os = "linux", target_os = "macos"))]

#[path = "../tests/support/mod.rs"]
mod support;

use rustix::{
    fs::{Mode, OFlags, fcntl_setfl, open},
    io::{FdFlags, fcntl_setfd},
    pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt},
    termios::{LocalModes, Winsize, tcgetattr, tcsetwinsize},
};
use serde_json::json;
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// The end of the status line once the core takes a new message. During a turn
/// it says how to stop instead.
const IDLE: &str = "/ commands";

fn reply(item: serde_json::Value) -> String {
    let event = json!({"type":"response.completed", "response":{"output":[item]}});
    format!("data: {event}\n\n")
}

fn answer(text: &str) -> String {
    reply(json!({"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":text}]}))
}

/// Install the terminal beside a core that streams without pause until `typed`
/// is set, so the pipe stays full. No model that Psyche Core asks here supplies
/// such a load. Returns the words sent meanwhile.
fn flooding_core(
    root: &Path,
    typed: Arc<AtomicBool>,
) -> (PathBuf, thread::JoinHandle<serde_json::Value>) {
    let program = root.join("psyche-terminal");
    fs::copy(env!("CARGO_BIN_EXE_psyche-terminal"), &program).unwrap();
    let core = root.join("psyche");
    fs::write(
        &core,
        "#!/bin/sh\n[ \"$1\" = rpc ] || exit 1\nexec 3<&0\n\
         /bin/cat <&3 >\"$0.in\" &\nexec /bin/cat \"$0.out\" 3<&-\n",
    )
    .unwrap();
    fs::set_permissions(&core, fs::Permissions::from_mode(0o755)).unwrap();
    let pipes = [root.join("psyche.in"), root.join("psyche.out")];
    assert!(
        Command::new("mkfifo")
            .args(&pipes)
            .status()
            .unwrap()
            .success()
    );

    let script = thread::spawn(move || {
        let mut requests = BufReader::new(File::open(&pipes[0]).unwrap()).lines();
        let mut next = |kind: &str| {
            loop {
                let line = requests.next().unwrap().unwrap();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                // The screen asks these by itself and can do without an answer.
                if request["type"] != "status" && request["type"] != "debug" {
                    assert_eq!(request["type"], kind, "{request}");
                    return request;
                }
            }
        };
        let mut events = File::options().write(true).open(&pipes[1]).unwrap();
        let mut send =
            |event: serde_json::Value| events.write_all(format!("{event}\n").as_bytes()).unwrap();
        send(json!({"type":"ready","version":1,"session":"flood-test","resumed":false}));
        let id = &next("prompt")["id"];
        send(json!({"type":"accepted","id":id,"run":"r","message":"m1"}));
        // Number the lines because the screen redraws only rows that change.
        // Open with a book-length answer so any work per frame that grows
        // with the whole text shows up as slow typing.
        let mut say = |text: String| send(json!({"type":"text","run":"r","text":text}));
        for n in 0..200 {
            say(format!("book {n} Three jars of plums remain.\n").repeat(200));
        }
        for n in 0.. {
            if typed.load(Ordering::Relaxed) {
                break;
            }
            say(format!("flood {n}\n").repeat(100));
        }
        let words = next("words");
        send(json!({"type":"accepted","id":words["id"],"run":"r","message":"m2"}));
        send(json!({"type":"done","seq":9,"run":"r","answer":"Stream over"}));
        let id = &next("close")["id"];
        send(json!({"type":"closed","id":id}));
        words
    });
    (program, script)
}

fn launch(root: &Path, gateway: &support::Gateway) -> (File, File, LocalModes, Child) {
    let _core = support::binary(); // Install the worker alongside both programs.
    let program = Path::new(env!("CARGO_BIN_EXE_psyche-terminal"));
    open_terminal(program, root, &gateway.base_url())
}

fn open_terminal(program: &Path, root: &Path, gateway: &str) -> (File, File, LocalModes, Child) {
    fs::create_dir(root.join("work")).unwrap();
    let mut command = Command::new(program);
    command
        .env_clear()
        .env("PSYCHE_SEAT_STORAGE", "file")
        .env("PSYCHE_APPROVALS", "every")
        .args(["--session", "terminal-test"]);
    attach(command, &root.join("work"), root, gateway)
}

/// Run a program that shows the full screen in a new terminal.
fn attach(
    mut command: Command,
    folder: &Path,
    root: &Path,
    gateway: &str,
) -> (File, File, LocalModes, Child) {
    let master = File::from(openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap());
    fcntl_setfd(&master, FdFlags::CLOEXEC).unwrap();
    fcntl_setfl(&master, OFlags::NONBLOCK).unwrap();
    grantpt(&master).unwrap();
    unlockpt(&master).unwrap();
    let slave = File::from(
        open(
            ptsname(&master, vec![]).unwrap(),
            OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap(),
    );
    resize(&slave, 160);
    let before = tcgetattr(&slave).unwrap().local_modes;
    // A test may have blanked the default model.
    if !command.get_envs().any(|(name, _)| name == "PSYCHE_MODEL") {
        command.env("PSYCHE_MODEL", "fixture");
    }
    let child = command
        .current_dir(folder)
        .env("PSYCHE_HOME", root.join("home"))
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("PSYCHE_ENGINES", "none")
        .env("ICARUS_API_KEY", "fixture-only")
        .env("ICARUS_BASE_URL", gateway)
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .spawn()
        .unwrap();
    (master, slave, before, child)
}

fn resize(terminal: &File, columns: u16) {
    tcsetwinsize(
        terminal,
        Winsize {
            ws_col: columns,
            ws_row: 18,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap();
}

/// Drops the escapes that only set a style. One may arrive split between reads.
#[derive(Default)]
struct Unstyled {
    escape: Vec<u8>,
}

impl Unstyled {
    fn read(&mut self, bytes: &[u8], text: &mut Vec<u8>) {
        for &byte in bytes {
            if byte == 0x1b {
                text.append(&mut self.escape);
            } else if self.escape.is_empty() {
                text.push(byte);
                continue;
            }
            self.escape.push(byte);
            if byte.is_ascii_alphabetic() {
                if byte != b'm' {
                    text.append(&mut self.escape);
                }
                self.escape.clear();
            }
        }
    }
}

/// Wait for text on the screen, whatever its colors.
fn reader(mut input: File) -> impl FnMut(&str) {
    let mut output = Vec::new();
    let mut unstyled = Unstyled::default();
    move |word| {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut buffer = [0; 4096];
        loop {
            if let Some(i) = output
                .windows(word.len())
                .position(|w| w == word.as_bytes())
            {
                output.drain(..i + word.len());
                return;
            }
            assert!(
                Instant::now() < deadline,
                "Waiting for {word} in {}",
                String::from_utf8_lossy(&output).replace("\x1b", "E")
            );
            match input.read(&mut buffer) {
                Ok(0) => panic!("Terminal closed before {word}"),
                Ok(n) => unstyled.read(&buffer[..n], &mut output),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5))
                }
                Err(e) => panic!("Reading terminal before {word}: {e}"),
            }
        }
    }
}

/// Wait for a program to exit, and show its last output if it does not.
fn ended(name: &str, child: &mut Child, mut screen: &File) -> ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(15);
    let (mut output, mut buffer) = (Vec::new(), [0; 4096]);
    loop {
        let status = child.try_wait().unwrap();
        // A full terminal would hold up the program. A closed one says nothing.
        while let Ok(n @ 1..) = screen.read(&mut buffer) {
            output.extend_from_slice(&buffer[..n]);
        }
        if let Some(status) = status {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let output = String::from_utf8_lossy(&output).replace('\x1b', "E");
            panic!("The {name} did not exit. Its last output: {output}");
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn losing_the_terminal_exits_even_without_a_hangup_signal() {
    let root = tempfile::tempdir().unwrap();
    let gateway = support::Gateway::new(vec![]);
    let (master, _slave, _, mut child) = launch(root.path(), &gateway);
    reader(master)(IDLE); // Dropping the only master disconnects the terminal.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert_eq!(status.code(), Some(1));
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("Terminal client kept running after disconnect");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_message_entered_before_the_core_is_ready_goes_out_once_it_is() {
    let root = tempfile::tempdir().unwrap();
    let program = root.path().join("psyche-terminal");
    fs::copy(env!("CARGO_BIN_EXE_psyche-terminal"), &program).unwrap();
    let core = root.path().join("psyche");
    let ready = json!({"type":"ready","version":1,"session":"slow-test","resumed":false});
    fs::write(
        &core,
        format!(
            r#"#!/bin/sh
[ "$1" = rpc ] || exit 1
until [ -e "$0.go" ]; do sleep 0.05; done
echo '{ready}'
while read -r line; do
    id=${{line#*\"id\":}}
    id=${{id%%[,\}}]*}}
    case $line in
    *'"type":"status"'*)
        echo "{{\"type\":\"status\",\"id\":$id,\"run\":null}}" ;;
    *'"type":"prompt"'*)
        echo "$line" >>"$0.in"
        echo "{{\"type\":\"accepted\",\"id\":$id,\"run\":\"r\",\"message\":\"1\"}}"
        echo '{{"type":"done","seq":2,"run":"r","answer":"Nine plums"}}' ;;
    *'"type":"close"'*)
        echo "{{\"type\":\"closed\",\"id\":$id}}"
        exit ;;
    esac
done
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&core, fs::Permissions::from_mode(0o755)).unwrap();
    let (mut master, _slave, _, mut child) = open_terminal(&program, root.path(), "");
    let mut until = reader(master.try_clone().unwrap());
    until("What should we work on?");
    master.write_all(b"Count plums\r").unwrap();
    until("Queued: Count plums");
    fs::write(root.path().join("psyche.go"), "").unwrap();
    until("Nine plums");
    until(IDLE);
    let sent = fs::read_to_string(root.path().join("psyche.in")).unwrap();
    assert_eq!(sent.matches("Count plums").count(), 1, "{sent}");
    master.write_all(b"\x04").unwrap();
    until("\x1b[?1049l");
    assert!(ended("terminal", &mut child, &master).success());
}

#[test]
fn a_core_that_crashes_leaves_its_own_reason_on_the_shell() {
    let root = tempfile::tempdir().unwrap();
    let program = root.path().join("psyche-terminal");
    fs::copy(env!("CARGO_BIN_EXE_psyche-terminal"), &program).unwrap();
    let core = root.path().join("psyche");
    let ready = json!({"type":"ready","version":1,"session":"crash-test","resumed":false});
    fs::write(
        &core,
        format!(
            "#!/bin/sh\n[ \"$1\" = rpc ] || exit 1\necho '{ready}'\nsleep 1\n\
             echo 'psyche: the plum store is damaged' >&2\nexit 9\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&core, fs::Permissions::from_mode(0o755)).unwrap();
    let said = root.path().join("stderr");
    let mut command = Command::new(&program);
    command.stderr(File::create(&said).unwrap());
    let (master, _slave, _, mut child) = attach(command, root.path(), root.path(), "");
    let mut until = reader(master.try_clone().unwrap());
    until("\x1b[<1u");
    until("\x1b[?1049l");
    assert_eq!(ended("terminal", &mut child, &master).code(), Some(1));
    let said = fs::read_to_string(said).unwrap();
    assert!(said.contains("the plum store is damaged"), "{said}");
    assert!(said.contains("exit status: 9"), "{said}");
}

#[test]
fn only_a_deliberate_choice_reaches_the_real_core_and_the_terminal_is_restored() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    let write = |name| {
        reply(json!({"type":"function_call","call_id":name,"name":"write",
        "arguments":json!({"path":name,"content":"approved"}).to_string()}))
    };
    let gateway = support::Gateway::new(vec![
        write("first.txt"),
        answer("First result"),
        write("second.txt"),
        answer("Second result"),
        write("third.txt"),
        answer("Third result"),
    ]);

    let (mut master, slave, before, mut child) = launch(root.path(), &gateway);
    let mut until = reader(master.try_clone().unwrap());
    until(IDLE);
    master.write_all(b"First\r\t\r").unwrap();
    until("Permission for one irreversible action");
    until("Irreversible. Core knows no undo.");
    until("first.txt");
    until("Waiting for keys to be released");
    master.write_all(b"\t\r").unwrap();
    until("tab choose");
    master.write_all(b"\r").unwrap();
    until("First result");
    until(IDLE);
    assert!(!work.join("first.txt").exists());
    master.write_all(b"Second\r").unwrap();
    until("second.txt");
    until("tab choose");
    master.write_all(b"\t\r").unwrap();
    until("Second result");
    until(IDLE);
    assert_eq!(
        fs::read_to_string(work.join("second.txt")).unwrap(),
        "approved"
    );

    master.write_all(b"Third\r").unwrap();
    until("third.txt");
    until("tab choose");
    master.write_all(b"r").unwrap();
    until("Refusal reason");
    master.write_all(b"private review pending\r").unwrap();
    until("Refusal reason received.");
    until("Third result");
    until(IDLE);
    assert!(!work.join("third.txt").exists());
    let requests = gateway.requests();
    assert_eq!(requests.len(), 6);
    assert!(requests[1].to_string().contains("Permission denied."));
    assert!(requests[5].to_string().contains("Permission denied."));
    assert!(!requests[5].to_string().contains("private review pending"));
    master.write_all(b"\x04").unwrap();
    until("\x1b[?1049l");
    assert!(ended("terminal", &mut child, &master).success());
    assert_eq!(tcgetattr(&slave).unwrap().local_modes, before);
}

#[test]
fn signing_in_and_out_keeps_the_screen_and_sends_nothing_to_the_model() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    // It paints and asks for a terminal, as an official client can.
    let client = root.path().join("claude");
    fs::write(
        &client,
        "#!/bin/sh\ncase $2 in\nlogin)\n  printf '\\033[2J\\033[1mOpen the page\\033[0m\\n'\n  stty sane </dev/tty 2>/dev/null &\n  \
         echo '{\"claudeAiOauth\":{}}' >\"$CLAUDE_CONFIG_DIR/.credentials.json\" ;;\n\
         logout) rm \"$CLAUDE_CONFIG_DIR/.credentials.json\" ;;\nesac\n",
    )
    .unwrap();
    fs::set_permissions(&client, fs::Permissions::from_mode(0o755)).unwrap();
    let gateway = support::Gateway::new(vec![]);
    let mut command = support::binary();
    command
        .env_remove("PSYCHE_PRESET")
        .env_remove("PSYCHE_APPROVALS")
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("PSYCHE_CLAUDE_CLI", &client);
    let (mut master, slave, before, mut child) =
        attach(command, &work, root.path(), &gateway.base_url());
    let mut until = reader(master.try_clone().unwrap());
    until(IDLE);
    let raw = tcgetattr(&slave).unwrap().local_modes;
    master.write_all(b"/login claude my work\r").unwrap();
    until("Open the page");
    until("Remembered the account my work.");
    until("The sign-in is complete.");
    master.write_all(b"/accounts\r").unwrap();
    until("Sign-ins and stored keys");
    until("claude  my work");
    master.write_all(b"/accounts pin claude my work\r").unwrap();
    until("Pinned claude to my work.");
    master
        .write_all(b"/accounts order claude \"my work\"\r")
        .unwrap();
    until("The order for claude is my work.");
    master.write_all(b"/logout claude my work\r").unwrap();
    until("Signed out of claude (account: my work).");
    assert_eq!(tcgetattr(&slave).unwrap().local_modes, raw);
    master.write_all(b"/login sk-private-marker\r").unwrap();
    until("For an API key, run psyche key set NAME");
    assert!(gateway.requests().is_empty());
    // The refused line is still in the composer.
    master.write_all(b"\x03").unwrap();
    until("Ctrl+C again leaves.");
    master.write_all(b"\x03").unwrap();
    until("\x1b[?1049l");
    assert!(ended("terminal", &mut child, &master).success());
    assert_eq!(tcgetattr(&slave).unwrap().local_modes, before);
}

#[test]
fn the_first_interrupt_clears_the_input_and_the_second_leaves() {
    let root = tempfile::tempdir().unwrap();
    let gateway = support::Gateway::new(vec![answer("It arrived")]);
    let (mut master, _slave, _, mut child) = launch(root.path(), &gateway);
    let mut until = reader(master.try_clone().unwrap());
    until(IDLE);
    master.write_all(b"Dear Mara\x03").unwrap();
    until("Ctrl+C again leaves.");
    assert!(child.try_wait().unwrap().is_none());
    // The text comes back and can be sent.
    master.write_all(b"\x1b[A\r").unwrap();
    until("It arrived");
    until(IDLE);
    assert!(inputs(&gateway)[0].contains("Dear Mara"));
    // The newer protocol sends Ctrl+C with the Korean letter of its key.
    master.write_all(b"Never sent\x1b[12618;5u").unwrap();
    until("Ctrl+C again leaves.");
    master.write_all(b"\x1b[12618::99;5u").unwrap();
    until("\x1b[?1049l");
    assert!(child.wait().unwrap().success());
    assert_eq!(gateway.requests().len(), 1);
}

/// Install the terminal beside a core with one answer, and open it in a shell
/// whose clipboard programs are `script`.
fn beside_a_clipboard(root: &Path, script: &str, remote: bool) -> (File, File, Child) {
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    for name in ["pbcopy", "xclip", "wl-copy"] {
        let path = bin.join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let _core = support::binary();
    let gateway = support::Gateway::new(vec![answer("Three **ripe** plums")]);
    fs::create_dir(root.join("work")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_psyche-terminal"));
    command
        .env_clear()
        .env("PSYCHE_SEAT_STORAGE", "file")
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("DISPLAY", ":0")
        .env("PSYCHE_APPROVALS", "every");
    if remote {
        command.env("SSH_TTY", "/dev/ttys000");
    }
    let (mut master, slave, _, child) =
        attach(command, &root.join("work"), root, &gateway.base_url());
    let mut until = reader(master.try_clone().unwrap());
    until(IDLE);
    master.write_all(b"Count them\r").unwrap();
    until("plums");
    until(IDLE);
    (master, slave, child)
}

/// Press the left button on the first row of the answer, move to the end of it and
/// let go. The question stands in the second row, and the answer in the fourth.
const DRAG: &[u8] = b"\x1b[<0;3;4M\x1b[<32;9;4M\x1b[<32;60;4M\x1b[<0;60;4m";

#[test]
fn letting_go_of_the_mouse_copies_and_leaving_gives_the_mouse_back() {
    let root = tempfile::tempdir().unwrap();
    let kept = root.path().join("kept");
    let script = format!(
        "echo \"$LC_ALL\" >\"{0}.env\"; cat >\"{0}\"",
        kept.display()
    );
    let (mut master, _slave, mut child) = beside_a_clipboard(root.path(), &script, false);
    let mut until = reader(master.try_clone().unwrap());
    master.write_all(DRAG).unwrap();
    until("Copied 16 characters");
    assert_eq!(fs::read_to_string(&kept).unwrap(), "Three ripe plums");
    assert_eq!(
        fs::read_to_string(root.path().join("kept.env")).unwrap(),
        "en_US.UTF-8\n"
    );
    // The command takes the Markdown as the model wrote it.
    master.write_all(b"/copy \r").unwrap();
    until("Copied 20 characters");
    assert_eq!(fs::read_to_string(&kept).unwrap(), "Three **ripe** plums");
    master.write_all(b"\x04").unwrap();
    for off in ["\x1b[?1003l", "\x1b[?1002l", "\x1b[?1000l", "\x1b[?1049l"] {
        until(off);
    }
    assert!(ended("terminal", &mut child, &master).success());
}

#[test]
fn a_copy_that_nobody_confirmed_is_never_called_copied() {
    // A program that fails, and a terminal at the other end of SSH.
    for (remote, says) in [
        (false, "Not copied ("),
        (true, "Asked the terminal to copy"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let (mut master, _slave, mut child) =
            beside_a_clipboard(root.path(), "cat >/dev/null; exit 1", remote);
        let mut until = reader(master.try_clone().unwrap());
        master.write_all(DRAG).unwrap();
        if remote {
            until("\x1b]52;c;VGhyZWUgcmlwZSBwbHVtcw==\x1b\\");
        }
        until(says);
        master.write_all(b"\x04").unwrap();
        until("\x1b[?1049l");
        assert!(ended("terminal", &mut child, &master).success());
    }
}

/// `psyche` in `folder` with only the settings of the scripted gateway.
fn start(
    root: &Path,
    folder: &Path,
    gateway: &support::Gateway,
    args: &[&str],
) -> (File, Child, impl FnMut(&str) + use<>) {
    let mut command = support::binary();
    command
        .env_remove("PSYCHE_PRESET")
        .env_remove("PSYCHE_APPROVALS")
        .args(args);
    let (master, _slave, _, child) = attach(command, folder, root, &gateway.base_url());
    let until = reader(master.try_clone().unwrap());
    (master, child, until)
}

fn inputs(gateway: &support::Gateway) -> Vec<String> {
    let requests = gateway.requests();
    requests.iter().map(|r| r["input"].to_string()).collect()
}

#[test]
fn psyche_alone_starts_afresh_and_an_earlier_conversation_is_one_step_away() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    let gateway = support::Gateway::new(vec![
        reply(
            json!({"type":"function_call","call_id":"save","name":"write",
            "arguments":json!({"path":"plum.txt","content":"ripe"}).to_string()}),
        ),
        answer("Saved the plum note"),
        answer("A quiet orchard"),
        answer("The note says ripe"),
        answer("Still ripe"),
    ]);
    let open = |args: &[&str]| start(root.path(), &work, &gateway, args);

    let (mut master, mut child, mut until) = open(&[]);
    until(IDLE);
    master.write_all(b"Write a plum note\r").unwrap();
    // The write ran without a question on the way.
    until("Saved the plum note");
    assert_eq!(fs::read_to_string(work.join("plum.txt")).unwrap(), "ripe");
    // The hint returns once the turn has ended. Until then the command is refused.
    until(IDLE);
    master.write_all(b"/exit\r").unwrap();
    until("\x1b[?1049l");
    until("Continue this conversation with: psyche resume s1");
    assert!(ended("terminal", &mut child, &master).success());

    // The same folder starts over and offers the earlier conversation.
    let (mut master, mut child, mut until) = open(&[]);
    until("P   S   Y   C   H   E");
    until("Write a plum note");
    until(IDLE);
    master.write_all(b"Hello\r").unwrap();
    until("A quiet orchard");
    until(IDLE);
    master.write_all(b"/new\r").unwrap();
    // Still the same process and the same screen.
    until("P   S   Y   C   H   E");
    until(IDLE);
    assert!(child.try_wait().unwrap().is_none());
    // F2 is the older one of the two.
    master.write_all(b"\x1b[12~").unwrap();
    until("Saved the plum note");
    until(IDLE);
    master.write_all(b"What does it say?\r").unwrap();
    until("The note says ripe");
    until(IDLE);
    master.write_all(b"\x04").unwrap();
    until("\x1b[?1049l");
    assert!(ended("terminal", &mut child, &master).success());

    // `resume` without a name continues the latest one in the full screen.
    let (mut master, mut child, mut until) = open(&["resume"]);
    until("The note says ripe");
    until(IDLE);
    master.write_all(b"And now?\r").unwrap();
    until("Still ripe");
    until(IDLE);
    master.write_all(b"\x04").unwrap();
    until("\x1b[?1049l");
    assert!(ended("terminal", &mut child, &master).success());

    let knows: Vec<_> = inputs(&gateway)
        .iter()
        .map(|r| r.contains("Write a plum note"))
        .collect();
    assert_eq!(knows, [true, true, false, true, true]);
}

#[test]
fn a_copy_opens_and_a_busy_conversation_leaves_the_screen_usable() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    let gateway = support::Gateway::new(vec![answer("Seven plums"), answer("Eight plums")]);
    let open = |args: &[&str]| start(root.path(), &work, &gateway, args);
    let (mut master, mut child, mut until) = open(&["chat", "--session", "jam", "Count"]);
    until("Seven plums");
    master.write_all(b"/exit\n").unwrap();
    assert!(ended("line chat", &mut child, &master).success());

    let (mut first, mut holder, mut seen) = open(&["resume", "jam"]);
    seen("Seven plums");
    seen(IDLE);
    let (mut master, mut child, mut until) = open(&[]);
    until(IDLE);
    master.write_all(b"/resume jam\r").unwrap();
    until("Cannot open jam: session is already open");
    until(IDLE);

    first.write_all(b"/fork\r").unwrap();
    seen("This is a copy of jam");
    seen(IDLE);
    first.write_all(b"One more\r").unwrap();
    seen("Eight plums");
    seen(IDLE);
    first.write_all(b"\x04").unwrap();
    seen("\x1b[?1049l");
    assert!(ended("copied conversation", &mut holder, &first).success());
    // The original is free now and never saw the message to its copy.
    master.write_all(b"/resume jam\r").unwrap();
    until("Seven plums");
    until(IDLE);
    master.write_all(b"/history\r").unwrap();
    until("Messages");
    master.write_all(b"\x04").unwrap();
    until("\x1b[?1049l");
    assert!(ended("terminal", &mut child, &master).success());
    let owner = psys_types::Owner::new("psyche", "local", "core").unwrap();
    let name = "jam".to_owned();
    let entries = psys_session_journal::Sessions::at(root.path().join("home/sessions"))
        .entries(&psys_types::SessionKey { owner, name })
        .unwrap();
    assert!(!format!("{:?}", entries.items).contains("One more"));
    assert!(inputs(&gateway)[1].contains("Seven plums"));
}

#[test]
fn an_earlier_conversation_resumes_with_its_own_model_when_there_is_no_default() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    let gateway = support::Gateway::new(vec![answer("Seven plums"), answer("Eight plums")]);
    let open = |args: &[&str]| start(root.path(), &work, &gateway, args);
    let (mut master, mut child, mut until) =
        open(&["chat", "--session", "jam", "--model", "own", "Count"]);
    until("Seven plums");
    master.write_all(b"/exit\n").unwrap();
    assert!(ended("line chat", &mut child, &master).success());

    let mut command = support::binary();
    command
        .env_remove("PSYCHE_PRESET")
        .env_remove("PSYCHE_APPROVALS")
        .env("PSYCHE_MODEL", "")
        .args(["resume", "jam"]);
    let (mut master, _slave, _, mut child) =
        attach(command, &work, root.path(), &gateway.base_url());
    let mut until = reader(master.try_clone().unwrap());
    until("Seven plums");
    until(IDLE);
    master.write_all(b"One more\r").unwrap();
    until("Eight plums");
    until(IDLE);
    master.write_all(b"\x04").unwrap();
    until("\x1b[?1049l");
    assert!(ended("terminal", &mut child, &master).success());
    let requests = gateway.requests();
    assert!(requests.iter().all(|request| request["model"] == "own"));
}

#[test]
fn undo_by_exact_edit_preserves_surrounding_text_and_requires_approval() {
    let root = tempfile::tempdir().unwrap();
    let arguments = json!({
        "path":"notes.txt", "edits":[{"oldText":"draft","newText":"original"}]
    })
    .to_string();
    let undo = |id: &str| {
        reply(json!({"type":"function_call","call_id":id,"name":"edit","arguments":arguments}))
    };
    let gateway = support::Gateway::new(vec![
        undo("first"),
        answer("First result"),
        undo("second"),
        answer("Second result"),
        undo("stale"),
        answer("Stale result"),
    ]);
    let (mut master, slave, before, mut child) = launch(root.path(), &gateway);
    let mut until = reader(master.try_clone().unwrap());
    until(IDLE);
    let path = root.path().join("work/notes.txt");
    let edited = "Title\nStatus: draft\nKeep this line.\n";
    let newer = "Title\nStatus: revised\nKeep this line.\n";
    let original = "Title\nStatus: original\nKeep this line.\n";
    for (prompt, keys, result, expected) in [
        ("Undo", "\r", "First result", edited),
        ("Undo again", "\t\r", "Second result", original),
        ("Undo stale", "\t\r", "Stale result", newer),
    ] {
        fs::write(&path, edited).unwrap();
        write!(master, "{prompt}\r").unwrap();
        until("Permission for one reversible action");
        until("Reversible. An inverse edit may work.");
        until(r#"File: "notes.txt""#);
        until(r#"Lose: "draft""#);
        until(r#"Replace with: "original""#);
        until(&arguments);
        until("tab choose");
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);
        if expected == newer {
            // The user saved a different version while the question was open.
            fs::write(&path, newer).unwrap();
        }
        master.write_all(keys.as_bytes()).unwrap();
        until(result);
        until(IDLE);
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    }
    assert!(
        gateway.requests()[1]
            .to_string()
            .contains("Permission denied.")
    );
    master.write_all(b"\x04").unwrap();
    until("\x1b[?1049l");
    assert!(ended("terminal", &mut child, &master).success());
    assert_eq!(tcgetattr(&slave).unwrap().local_modes, before);
}

#[test]
fn typing_stays_quick_and_loses_nothing_while_a_long_answer_streams() {
    let root = tempfile::tempdir().unwrap();
    let typed = Arc::new(AtomicBool::new(false));
    let (program, core) = flooding_core(root.path(), typed.clone());
    let (mut master, _slave, _, mut child) = open_terminal(&program, root.path(), "");
    let mut until = reader(master.try_clone().unwrap());
    until(IDLE);
    master.write_all(b"Start\r").unwrap();
    until("flood ");

    let words = "keep-the-build-steps-short"; // A trailing space would not redraw.
    let mut delays = Vec::new();
    for end in 1..=words.len() {
        let start = Instant::now();
        master.write_all(&words.as_bytes()[end - 1..end]).unwrap();
        until(&format!("( {}", &words[..end]));
        delays.push(start.elapsed());
        until("flood "); // The answer must keep moving between keystrokes too.
    }
    delays.sort();
    let (median, worst) = (delays[delays.len() / 2], delays[delays.len() - 1]);
    eprintln!("Echo while streaming: median {median:?}, worst {worst:?}");
    assert!(median < Duration::from_millis(200), "median {median:?}");
    assert!(worst < Duration::from_secs(2), "worst {worst:?}");

    // A burst longer than the keyboard queue arrives whole and in order.
    let burst: String = (0..100).map(|n| format!(" {n}")).collect();
    master.write_all(burst.as_bytes()).unwrap();
    until(" 99 ");
    master.write_all(b"\r").unwrap();
    until("Waiting..."); // Enter also went through before the stream ended.
    typed.store(true, Ordering::Relaxed);
    until("Stream over");
    until(IDLE);
    master.write_all(b"\x04").unwrap();
    until("\x1b[?1049l");
    assert!(ended("terminal", &mut child, &master).success());
    let sent = core.join().unwrap();
    assert_eq!(sent["text"], format!("{words}{burst}"));
    assert_eq!(sent["when"], "interrupt");
}

#[test]
fn colors_are_on_by_default_and_no_color_turns_every_style_off() {
    for no_color in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let gateway = support::Gateway::new(vec![]);
        let _core = support::binary();
        let mut command = Command::new(env!("CARGO_BIN_EXE_psyche-terminal"));
        command
            .env_clear()
            .env("PSYCHE_SEAT_STORAGE", "file")
            .args(["--session", "terminal-test"]);
        if no_color {
            command.env("NO_COLOR", "1");
        }
        let (mut master, _slave, _, mut child) =
            attach(command, root.path(), root.path(), &gateway.base_url());
        let mut output = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut left = false;
        while !output.windows(8).any(|w| w == b"\x1b[?1049l") {
            assert!(Instant::now() < deadline, "The screen never closed");
            let mut buffer = [0; 4096];
            match master.read(&mut buffer) {
                Ok(n) => output.extend_from_slice(&buffer[..n]),
                Err(_) => thread::sleep(Duration::from_millis(5)),
            }
            if !left && output.windows(8).any(|w| w == b"commands") {
                master.write_all(b"\x04").unwrap();
                left = true;
            }
        }
        assert!(ended("terminal", &mut child, &master).success());
        let mut text = Vec::new();
        Unstyled::default().read(&output, &mut text);
        assert_eq!(text == output, no_color);
        // The input bar's opening bracket, accent on the tint.
        let bracket = "\x1b[48;2;32;38;47m\x1b[38;2;143;176;220m( ";
        let output = String::from_utf8(output).unwrap();
        assert_eq!(output.contains(bracket), !no_color);
        // The shell must not get the mouse back in a captured state.
        let last = |text: &str| output.rfind(text).unwrap();
        assert!(last("\x1b[?1000h") < last("\x1b[?1000l"));
        assert!(last("\x1b[?1000l") < last("\x1b[?1049l"));
        // Nor the keys in another form. Each screen keeps its own, so both ends
        // stand inside the full screen, and releases are never asked for.
        assert!(last("\x1b[?1049h") < last("\x1b[>5u"));
        assert!(last("\x1b[>5u") < last("\x1b[<1u"));
        assert!(last("\x1b[<1u") < last("\x1b[?1049l"));
        assert_eq!(output.matches("\x1b[>").count(), 1);
    }
}

#[test]
fn every_resize_repaints_the_whole_screen_and_keeps_unsent_text() {
    let root = tempfile::tempdir().unwrap();
    let gateway = support::Gateway::new(vec![answer("Only result")]);
    let git = Command::new("git")
        .args(["init", "-q"])
        .arg(root.path())
        .status();
    assert!(git.unwrap().success());
    let (mut master, slave, _, mut child) = launch(root.path(), &gateway);
    let mut until = reader(master.try_clone().unwrap());
    until(IDLE);
    master.write_all(b"Start\r").unwrap();
    until("Only result");
    until(IDLE);
    // Decomposed Hangul must come back as the same two syllables.
    let draft = "\u{1112}\u{1161}\u{11ab}\u{ae00}";
    master.write_all(draft.as_bytes()).unwrap();
    until(&format!("( {draft}"));
    // 200 and 160 columns share one split, so only a full repaint clears old cells.
    for columns in [200, 160, 159, 140, 121, 120, 80, 160] {
        resize(&slave, columns);
        rustix::process::kill_process(
            rustix::process::Pid::from_child(&child),
            rustix::process::Signal::WINCH,
        )
        .unwrap();
        until("\x1b[2J");
        if columns >= 140 {
            until("\u{2502}  Session"); // The board starts on the first row.
        }
        until("Only result");
        until(&format!("( {draft}"));
        until(IDLE);
    }
    // Two backspaces remove both syllables and leave an empty field.
    master.write_all(b"\x7f\x7f").unwrap();
    until("( Send a message");
    master.write_all(b"\x04").unwrap();
    until("\x1b[?1049l");
    assert!(ended("terminal", &mut child, &master).success());
}

/// The screen covers what the core writes to stderr.
#[test]
fn a_folder_that_stays_in_files_says_so_on_the_screen() {
    let root = tempfile::tempdir().unwrap();
    let gateway = support::Gateway::new(vec![]);
    let _core = support::binary(); // Install the worker alongside both programs.
    fs::create_dir(root.path().join("work")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_psyche-terminal"));
    command.env_clear().env("PSYCHE_POSTGRES_PROGRAMS", "");
    let folder = root.path().join("work");
    let (master, _slave, _, mut child) = attach(command, &folder, root.path(), &gateway.base_url());
    reader(master.try_clone().unwrap())("has no PostgreSQL");
    child.kill().unwrap();
    child.wait().unwrap();
}
