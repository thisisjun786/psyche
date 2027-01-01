// SPDX-License-Identifier: AGPL-3.0-only
//! End everything that carries the mark of one slot. The mark is in the
//! environment, so it also finds programs that left their parent, and those
//! of a worker that crashed. macOS hides the environment of its own programs,
//! so there the slot's folder and the descent of a process count as well.
#[cfg(not(target_os = "macos"))]
use rustix::process::{Pid, Signal};
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

pub(super) enum Left {
    Running(Vec<u32>),
    /// The processes cannot be listed, so nothing is known.
    Unknown(io::Error),
}

/// `place` is the folder of the slot, without links.
pub(super) fn end(mark: &str, place: &Path) -> Result<(), Left> {
    let until = Instant::now() + Duration::from_secs(5);
    let mut quiet = false;
    loop {
        let found = marked(mark, place).map_err(Left::Unknown)?;
        if found.is_empty() {
            // One that started during the first look shows up in the second.
            if quiet {
                return Ok(());
            }
            quiet = true;
            continue;
        }
        quiet = false;
        if Instant::now() > until {
            return Err(Left::Running(found.into_iter().map(number).collect()));
        }
        for process in found {
            kill(process, mark);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "macos")]
use psys_tools::slot_processes as marked;

#[cfg(target_os = "macos")]
fn number(process: psys_tools::SlotProcess) -> u32 {
    process.pid()
}

#[cfg(target_os = "macos")]
fn kill(process: psys_tools::SlotProcess, _: &str) {
    process.kill();
}

#[cfg(not(target_os = "macos"))]
fn number(pid: u32) -> u32 {
    pid
}

#[cfg(target_os = "linux")]
fn marked(mark: &str, _: &Path) -> io::Result<Vec<u32>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc")? {
        let name = entry?.file_name();
        let Some(pid) = name.to_str().and_then(|name| name.parse().ok()) else {
            continue;
        };
        if has(pid, mark) {
            found.push(pid);
        }
    }
    Ok(found)
}

/// False for a process of another user and for one that has ended.
#[cfg(target_os = "linux")]
fn has(pid: u32, mark: &str) -> bool {
    std::fs::read(format!("/proc/{pid}/environ")).is_ok_and(|text| {
        text.split(|&b| b == 0)
            .any(|field| field == mark.as_bytes())
    })
}

/// Hold the process before looking again, so the signal cannot reach another
/// one that got its number.
#[cfg(target_os = "linux")]
fn kill(pid: u32, mark: &str) {
    use rustix::process::{PidfdFlags, pidfd_open, pidfd_send_signal};
    let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return;
    };
    if let Ok(process) = pidfd_open(pid, PidfdFlags::empty())
        && has(pid.as_raw_nonzero().get().cast_unsigned(), mark)
    {
        let _ = pidfd_send_signal(&process, Signal::KILL);
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn marked(mark: &str, _: &Path) -> io::Result<Vec<u32>> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-Eww", "-axo", "pid=,command="])
        .env_remove("PSYCHE_SLOT")
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("ps failed"));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text
        .lines()
        .filter(|line| line.split(' ').any(|field| field == mark))
        .filter_map(|line| line.trim_start().split(' ').next()?.parse().ok())
        .collect())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn kill(pid: u32, mark: &str) {
    if let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw)
        && marked(mark, Path::new(""))
            .is_ok_and(|now| now.contains(&pid.as_raw_nonzero().get().cast_unsigned()))
    {
        let _ = rustix::process::kill_process(pid, Signal::KILL);
    }
}
