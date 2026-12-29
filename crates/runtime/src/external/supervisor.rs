// SPDX-License-Identifier: AGPL-3.0-only
//! One single-threaded process per launch. Only this process attests to exit.
mod confine;
mod filter;

use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    path::Path,
    process::{Child, Command, Stdio},
};

fn checked(result: libc::c_long) -> io::Result<libc::c_long> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn pidfd(pid: libc::pid_t) -> io::Result<OwnedFd> {
    // SAFETY: on success the kernel returns a new descriptor.
    unsafe {
        let fd = checked(libc::syscall(libc::SYS_pidfd_open, pid, 0))?;
        Ok(OwnedFd::from_raw_fd(fd as i32))
    }
}

fn poll(fds: &mut [libc::pollfd], timeout: i32) -> io::Result<bool> {
    loop {
        // SAFETY: the slice describes exactly the writable poll entries.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) };
        if n >= 0 {
            return Ok(n > 0);
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

fn watch(fd: i32) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}

pub(super) fn run(worker: &Path, proof: &Path) -> io::Result<bool> {
    let id = std::env::var("PSYCHE_LAUNCH").map_err(io::Error::other)?;
    if id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()) || !worker.is_absolute() {
        return Ok(false);
    }
    let pid = std::process::id();
    let marker = format!("{id} {pid} {}", super::started(pid)?);
    // SAFETY: this is a dedicated process before the first child. Restore
    // waitable children even when the host ignored SIGCHLD.
    unsafe {
        libc::umask(0o077);
        if libc::signal(libc::SIGCHLD, libc::SIG_DFL) == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
        checked(libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0).into())?;
    }

    let success = released(worker)?;
    let mut file = File::create_new(proof)?;
    file.write_all(marker.as_bytes())?;
    file.sync_all()?;
    Ok(success)
}

fn released(worker: &Path) -> io::Result<bool> {
    // Check the original parent after pinning the host. A different process
    // may have inherited a pipe writer, even before the supervisor started.
    let expected = std::env::var("PSYCHE_HOST_PID")
        .ok()
        .and_then(|s| s.parse().ok());
    // SAFETY: getppid takes no arguments.
    let parent = unsafe { libc::getppid() };
    if expected != Some(parent) {
        return Ok(false);
    }
    let host = pidfd(parent)?;
    // SAFETY: exclude reparenting during pidfd_open.
    if unsafe { libc::getppid() } != parent {
        return Ok(false);
    }
    let mut gate = [watch(0), watch(host.as_raw_fd())];
    poll(&mut gate, -1)?;
    if gate[0].revents != libc::POLLIN || gate[1].revents != 0 {
        return Ok(false);
    }
    // The host writes exactly one atomic frame.
    let mut frame = [0; super::MAX_FRAME + 1];
    let len = File::from(io::stdin().as_fd().try_clone_to_owned()?).read(&mut frame)?;
    let request = &frame[..len];
    if len > super::MAX_FRAME
        || !request
            .strip_suffix(b"\n")
            .is_some_and(|line| !line.contains(&b'\n'))
        || poll(&mut gate, 0)?
    {
        return Ok(false);
    }
    // No worker exists on setup failure. Command also reaps failed execs.
    let Ok(child) = launch(worker, request) else {
        return Ok(false);
    };
    supervise(child, host)
}

fn launch(worker: &Path, frame: &[u8]) -> io::Result<Child> {
    // One atomic PIPE_BUF-sized request. A worker that never reads cannot
    // block the supervisor, and it never inherits the control pipe.
    let (reader, mut writer) = io::pipe()?;
    writer.write_all(frame)?;
    drop(writer);
    let sandbox = confine::Sandbox::new(worker)?;
    let mut command = Command::new(worker);
    command.env_clear().stdin(reader).stderr(Stdio::null());
    // SAFETY: all allocations and path resolution precede fork. The callback
    // does only descriptor and kernel setup, then returns directly to exec.
    unsafe { command.pre_exec(move || sandbox.apply()) };
    command.spawn()
}

fn supervise(child: Child, host: OwnedFd) -> io::Result<bool> {
    let pid = child.id() as libc::pid_t;
    let outcome = wait_for_exit(pid, host);
    // Do not reap the leader (or allow its PID to be reused) until both
    // signals have been sent. Even a failed poll must tear down the group.
    let signals = kill(pid).and(kill(-pid));
    let status = reap(pid)?;
    signals?;
    Ok(outcome? && status == 0)
}

fn wait_for_exit(pid: libc::pid_t, host: OwnedFd) -> io::Result<bool> {
    let leader = pidfd(pid)?;
    let mut events = [watch(0), watch(host.as_raw_fd()), watch(leader.as_raw_fd())];
    poll(&mut events, -1)?;
    Ok(events[0].revents == 0 && events[1].revents == 0 && events[2].revents == libc::POLLIN)
}

fn kill(target: libc::pid_t) -> io::Result<()> {
    // SAFETY: the unreaped leader pins the PID and its private process group.
    if unsafe { libc::kill(target, libc::SIGKILL) } == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(err)
    }
}

fn reap(leader: libc::pid_t) -> io::Result<i32> {
    let mut exit = None;
    loop {
        let mut status = 0;
        // SAFETY: the status slot is writable. Only ECHILD proves that the
        // leader and every descendant adopted by this subreaper are gone.
        match unsafe { libc::waitpid(-1, &mut status, 0) } {
            -1 => {
                let err = io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(libc::ECHILD) => return exit.ok_or(err),
                    _ => return Err(err),
                }
            }
            pid if pid == leader => exit = Some(status),
            _ => {}
        }
    }
}
