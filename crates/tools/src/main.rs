//! One worker per launch. The parent sends the complete request only after
//! the launch record is durable. A broken pipe cannot release a partial act.
#[cfg(not(target_os = "macos"))]
mod confine;
mod files;
#[cfg(target_os = "linux")]
mod frozen;
#[cfg(any(target_os = "macos", test))]
mod seatbelt;
#[cfg(target_os = "linux")]
mod shelter;
mod web;

use catalog::Action;
use files::Reach;
use psys_tools::Kept;
use psys_tools::catalog;
use psys_tools::excerpt;
use psys_tools::output::{FILE, MAX_BYTES};
use psys_tools::pipeline;
use psys_tools::stencil;
use std::fs::{File, TryLockError};
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
#[cfg(target_os = "linux")]
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};

fn or_else(text: String, empty: &str) -> String {
    if text.is_empty() { empty.into() } else { text }
}

/// Whether the host chooses what to show from more than an ordinary result.
/// Without a scorer, or a word about what is wanted, it gets the ordinary one.
fn long(about: Option<&str>) -> bool {
    about.is_some_and(|about| !about.trim().is_empty()) && std::env::var_os(excerpt::LONG).is_some()
}

fn execute(action: Action, reach: Reach, lock: Option<&File>) -> Result<(String, bool), String> {
    let text = match action {
        Action::Read {
            path,
            offset,
            limit,
            about,
        } => {
            if let Some(bytes) = files::media_file(&path, reach)? {
                // The host must know before the first byte that no text comes.
                let told = io::stderr().write_all(FILE.as_bytes());
                told.and_then(|()| io::stdout().write_all(&bytes))
                    .map_err(|e| format!("cannot return the file: {e}"))?;
                return Ok((String::new(), true));
            }
            files::read_output(&path, offset, limit, long(about.as_deref()), reach)?
        }
        Action::Write { path, content } => files::write_file(&path, &content, reach)?,
        Action::Edit { path, edits } => {
            let replacements = edits
                .iter()
                .map(|edit| (edit.old_text.as_str(), edit.new_text.as_str()))
                .collect::<Vec<_>>();
            files::edit_file(&path, &replacements, reach)?
        }
        Action::Find {
            path,
            pattern,
            about,
        } => or_else(
            match (pattern, about.filter(|about| !about.trim().is_empty())) {
                (Some(pattern), None) => files::search_output(&path, &pattern, true, reach)?,
                (pattern, about) => {
                    let (pattern, long) = (pattern.as_deref(), long(about.as_deref()));
                    files::described(&path, pattern, &about.unwrap_or_default(), long, reach)?
                }
            },
            "No matching paths.",
        ),
        Action::Grep { path, pattern, .. } => or_else(
            files::search_output(&path, &pattern, false, reach)?,
            "No matching lines.",
        ),
        Action::Ls { path } => or_else(files::list_output(&path, reach)?, "Empty directory."),
        Action::Shell {
            command,
            background,
            ..
        } => return supervise(&command, background, lock),
        Action::WebFetch { url, offset, about } => {
            return Ok(looked_up(web::fetch(&url, offset, long(about.as_deref()))));
        }
        Action::WebSearch { query } => {
            let setting = |name| std::env::var(name).ok();
            let (own, url) = (setting(psys_tools::SEARCH_URL), setting(stencil::URL));
            let key = setting(stencil::KEY);
            let cloud = url.as_deref().zip(key.as_deref());
            let (found, pause) = web::search(&query, own.as_deref(), cloud);
            if let Some(pause) = pause {
                // Without the note the next search only asks the service again.
                let _ = io::stderr().write_all(stencil::note(pause).as_bytes());
            }
            return Ok(looked_up(found));
        }
    };
    Ok((text, true))
}

/// Being offline is ordinary, so say how to go on.
fn looked_up(found: Result<String, String>) -> (String, bool) {
    match found {
        Ok(text) => (text, true),
        Err(reason) => (
            format!(
                "Web lookup failed: {reason}. Try another address, or continue without the web and say what is unverified."
            ),
            false,
        ),
    }
}

// The trusted host puts the access mode first.
fn mode(flag: &str) -> bool {
    std::env::args_os().nth(1).as_deref() == Some(flag.as_ref())
}

/// How long one look for the host takes, in milliseconds.
const LOOK: i32 = 250;

/// Whether the host has gone. It holds the other end of this pipe while it
/// lives. This looks for up to `time` milliseconds, or without end below zero.
fn abandoned(time: i32) -> bool {
    let mut host = libc::pollfd {
        fd: libc::STDERR_FILENO,
        // macOS tells nothing about a closed pipe unless something is asked.
        events: libc::POLLHUP,
        revents: 0,
    };
    // SAFETY: one live entry that the call only writes to.
    let changed = unsafe { libc::poll(&raw mut host, 1, time) };
    changed > 0 && host.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
}

/// Take the folder for a call that can change files. The host hears of a wait,
/// so that neither a person nor a time limit takes it for a command that hangs.
fn take_folder() -> Result<File, String> {
    let failed = |error: io::Error| format!("cannot lock session folder: {error}");
    let folder = File::open(".").map_err(|e| e.to_string())?;
    match folder.try_lock() {
        Ok(()) => return Ok(folder),
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(error)) => return Err(failed(error)),
    }
    // A host that died meanwhile no longer wants this call.
    let tell = |note| io::stderr().write_all(note).map_err(failed);
    tell(catalog::FOLDER_BUSY)?;
    folder.lock().map_err(failed)?;
    tell(catalog::FOLDER_FREE)?;
    Ok(folder)
}

/// Free the folder once the host has died. Nobody can stop the command from
/// there any more, so it goes on like background work and holds up no other
/// session. Call this after the shell has started: a fork needs one thread.
fn free_without_host(lock: Option<&File>) {
    let Some(lock) = lock.and_then(|lock| lock.try_clone().ok()) else {
        return;
    };
    // Only Linux wakes a look without end. Regular looks would count there as
    // work of a command that hangs.
    let time = if cfg!(target_os = "linux") { -1 } else { LOOK };
    let watch = move || {
        while !abandoned(time) {}
        let _ = lock.unlock();
    };
    let _ = std::thread::Builder::new().spawn(watch);
}

/// Wait for the shell. In the background nothing limits it, so it ends with a
/// host that died before it could stop the command.
fn wait(mut shell: Child, background: bool, lock: Option<&File>) -> io::Result<ExitStatus> {
    free_without_host(lock);
    if background {
        while !abandoned(LOOK) {
            if let Some(status) = shell.try_wait()? {
                return Ok(status);
            }
        }
        // It may have ended by itself in between.
        let _ = shell.kill();
    }
    shell.wait()
}

fn supervise(
    command: &str,
    background: bool,
    lock: Option<&File>,
) -> Result<(String, bool), String> {
    #[cfg(target_os = "linux")]
    // SAFETY: this worker has not started children or threads.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
        return Err("cannot supervise shell descendants".into());
    }
    let required = mode("--confined");
    let full = mode("--unconfined");
    let kept = Kept::from_args(std::env::args_os().skip(1));
    if full {
        // Only a program that ignores hangups by itself counts as detached.
        // SAFETY: this worker is single-threaded and installs no handler.
        unsafe { libc::signal(libc::SIGHUP, libc::SIG_DFL) };
    }
    let program = if full {
        catalog::full_shell()
    } else if cfg!(target_os = "macos") || required {
        "/bin/sh"
    } else {
        // Bash, started as `sh` below, keeps the status of each stage in a
        // pipeline. Some systems have a smaller shell under that name.
        catalog::full_shell()
    };
    #[cfg(target_os = "macos")]
    let mut shell = if required {
        let root = std::fs::canonicalize(".")
            .map_err(|e| format!("shell confinement unavailable: {e}"))?;
        seatbelt::confined(&root, &kept)
            .ok_or("shell confinement requires a private session directory")?
    } else if !kept.is_empty() {
        seatbelt::around(&kept, program)
    } else {
        Command::new(program)
    };
    #[cfg(not(target_os = "macos"))]
    let mut shell = Command::new(program);
    #[cfg(not(target_os = "macos"))]
    if !full {
        use std::os::unix::process::CommandExt;
        shell.arg0("sh");
    }
    let checked = pipeline::supported(program)
        .then(|| pipeline::checked(command))
        .flatten();
    // Merge the command's stderr into its stdout. The worker's own stderr
    // carries completion metadata, never bytes of interrupted output.
    let errors = io::stdout()
        .as_fd()
        .try_clone_to_owned()
        .map_err(|e| e.to_string())?;
    shell
        .stdin(Stdio::null())
        .stderr(errors)
        .args(["-c", checked.as_deref().unwrap_or(command)]);
    #[cfg(target_os = "macos")]
    let (reader, writer) = io::pipe().map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    let status = {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;

        let fd = writer.as_raw_fd();
        // SAFETY: fcntl is async-signal-safe. Only the child duplicates
        // the live writer, above the shell's usual redirection slots.
        unsafe {
            shell.pre_exec(move || {
                if libc::fcntl(fd, libc::F_DUPFD, 10) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = shell
            .spawn()
            .map_err(|e| format!("cannot run shell: {e}"))?;
        drop(writer);
        wait(child, background, lock).map_err(|e| format!("cannot wait for shell: {e}"))?
    };
    #[cfg(not(target_os = "macos"))]
    let status = if required || !kept.is_empty() {
        if required {
            shell.env("PATH", "/usr/lib/klibc/bin:/usr/bin:/bin");
        }
        confined(shell, required, &kept, background, lock)?
    } else {
        shell
            .spawn()
            .and_then(|shell| wait(shell, background, lock))
            .map_err(|e| format!("cannot run shell: {e}"))?
    };
    let cleanup = || {
        psys_tools::finish_background(
            full,
            #[cfg(target_os = "macos")]
            reader.try_clone()?,
        )
    };
    let left = match cleanup() {
        Ok(left) => left,
        Err(_) => {
            // Keep this launch identity, the directory lock and (on Darwin)
            // the original pipe reader until termination is certain. A lost
            // parent must not make a failed status write abort cleanup.
            let _ = io::stderr().write_all(psys_tools::CLEANUP_UNCONFIRMED.as_bytes());
            loop {
                std::thread::sleep(std::time::Duration::from_millis(50));
                if cleanup().is_ok() {
                    break;
                }
            }
            std::process::exit(1);
        }
    };
    let ended = match (left.ended, full) {
        (true, true) => {
            "\nBackground processes ended. Start one with nohup or setsid to keep it running."
        }
        (true, false) => "\nBackground processes ended.",
        (false, _) => "",
    };
    let kept = if left.kept {
        "\nDetached processes keep running."
    } else {
        ""
    };
    eprint!("\n[{status}]{ended}{kept}");
    Ok((String::new(), status.success()))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn confined(
    mut shell: Command,
    required: bool,
    kept: &Kept,
    background: bool,
    lock: Option<&File>,
) -> Result<ExitStatus, String> {
    if required {
        confine::restrict_shell(Some(kept))?;
    }
    let shell = shell.spawn().map_err(|e| e.to_string())?;
    wait(shell, background, lock).map_err(|e| e.to_string())
}

#[cfg(target_os = "linux")]
fn confined(
    mut shell: Command,
    required: bool,
    kept: &Kept,
    mut background: bool,
    lock: Option<&File>,
) -> Result<ExitStatus, String> {
    // SAFETY: this standalone worker never creates threads. The child
    // inherits no runtime locks and immediately confines itself and execs.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err("could not start shell".into());
    }
    if pid == 0 {
        restrict(required, kept)?;
        return Err(format!("could not start shell: {}", shell.exec()));
    }
    free_without_host(lock);
    loop {
        let mut status = 0;
        // SAFETY: wait for the foreground child only, writing a live int.
        let options = if background { libc::WNOHANG } else { 0 };
        let child = unsafe { libc::waitpid(pid, &mut status, options) };
        if child == pid {
            return Ok(ExitStatus::from_raw(status));
        } else if child == 0 {
            if abandoned(LOOK) {
                // SAFETY: this child has not been reaped, so the id is its own.
                unsafe { libc::kill(pid, libc::SIGKILL) };
                background = false;
            }
        } else if child < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("shell wait failed: {error}"));
        }
    }
}

/// Cover the kept paths where the system allows it, then apply the sandbox if
/// it is required. An ordinary shell without a mount namespace runs as it is:
/// Landlock could only protect the paths by blocking writes in the home folder.
#[cfg(target_os = "linux")]
fn restrict(required: bool, kept: &Kept) -> Result<(), String> {
    let hidden = kept.files().next().is_some() || kept.folders().next().is_some();
    let covered = hidden && shelter::can_mount(kept);
    if covered {
        shelter::mount(kept).map_err(|e| format!("cannot protect Psyche's own files: {e}"))?;
    }
    if required {
        return confine::restrict_shell((hidden && !covered).then_some(kept));
    }
    // A sandboxed shell reaches nothing outside its own folder anyway.
    if kept.frozen().next().is_some() {
        frozen::hold(kept)
            .map_err(|e| format!("cannot keep the original folder from changes here: {e}"))?;
    }
    Ok(())
}

fn main() -> ExitCode {
    if let Some(status) = psys_tools::code_mode::worker_entry() {
        return status;
    }
    if let Some(status) = psys_tools::outbound::worker_entry() {
        return status;
    }
    if std::env::args_os().skip(1).any(|arg| arg == "--handshake")
        && io::stderr().write_all(catalog::WORKER_HELLO).is_err()
    {
        return ExitCode::FAILURE;
    }
    let mut bytes = Vec::new();
    if io::stdin()
        .take((MAX_BYTES + 6) as u64)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.pop() != Some(0xff)
    {
        return ExitCode::FAILURE;
    }
    if bytes.is_empty() || bytes.len() > MAX_BYTES + 4 {
        print!("Tool refused: arguments exceed the {MAX_BYTES}-byte limit");
        return ExitCode::from(psys_tools::TOOL_FAILED);
    }
    let Some((header, data)) = bytes.split_first_chunk::<4>() else {
        return ExitCode::FAILURE;
    };
    let Ok(data) = std::str::from_utf8(data) else {
        return ExitCode::FAILURE;
    };
    let Some((name, arguments)) = data.split_at_checked(u32::from_be_bytes(*header) as usize)
    else {
        return ExitCode::FAILURE;
    };
    let (text, success) = catalog::parse(name, arguments)
        .and_then(|action| {
            // Background work can last as long as the session, so it must
            // not keep every later edit waiting for the folder.
            let free = matches!(
                action,
                Action::Shell {
                    background: true,
                    ..
                }
            );
            let lock = if free || catalog::is_read(name) {
                None
            } else {
                Some(take_folder()?)
            };
            let reach = if mode("--unconfined") {
                Reach::Any
            } else {
                Reach::Session
            };
            execute(action, reach, lock.as_ref())
        })
        .unwrap_or_else(|reason| (format!("Tool refused: {reason}"), false));
    match io::stdout().write_all(text.as_bytes()) {
        Ok(()) if success => ExitCode::SUCCESS,
        Ok(()) => ExitCode::from(psys_tools::TOOL_FAILED),
        Err(_) => ExitCode::FAILURE,
    }
}
