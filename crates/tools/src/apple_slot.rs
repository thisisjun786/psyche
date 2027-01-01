//! The processes of one job slot. macOS hides the environment of its own
//! programs, such as `/bin/sh` and `/bin/sleep`, so the mark of the slot alone
//! misses them. Only for those does descent, or an orphan's folder, count.
use super::{Marker, arguments, info, listed, marked, timestamp};
use std::collections::{HashMap, HashSet};
use std::io;
use std::mem::size_of;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// A process at the moment it was listed. Its start tells it from a later one
/// with the same number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SlotProcess {
    pid: u32,
    start: u64,
}

struct Row {
    process: SlotProcess,
    parent: u32,
    group: u32,
    session: u32,
}

impl SlotProcess {
    #[must_use]
    pub fn pid(self) -> u32 {
        self.pid
    }

    /// End it, unless it is gone and another process has its number.
    pub fn kill(self) {
        if super::started(self.pid).is_ok_and(|start| start == self.start) {
            // SAFETY: kill takes two scalars. The listing refused PIDs below 2.
            unsafe { libc::kill(self.pid as i32, libc::SIGKILL) };
        }
    }
}

/// Every process that carries `mark`, a whole `NAME=value`, and every one with
/// a hidden environment that belongs to the slot in the folder `place`:
///
/// - its parent, or the leader of its group or session, belongs to the slot
/// - it runs inside `place`, and this process started it or its parent is gone
///
/// Someone's own shell that looks around in `place` has a living parent
/// elsewhere, so it stays.
///
/// # Errors
/// Fails if the processes cannot be listed.
pub fn slot_processes(mark: &str, place: &Path) -> io::Result<Vec<SlotProcess>> {
    let own = std::process::id();
    // SAFETY: geteuid has no arguments and cannot fail.
    let user = unsafe { libc::geteuid() };
    let mut data = arguments()?;
    let mut found = Vec::new();
    let mut members = HashSet::new();
    let mut hidden = Vec::new();
    for pid in listed()? {
        let Ok(pid) = u32::try_from(pid) else {
            continue;
        };
        // One that ended or belongs to another user cannot be read.
        let Ok(task) = info(pid) else { continue };
        let Ok(start) = timestamp(&task) else {
            continue;
        };
        if pid == own || task.pbi_uid != user || task.pbi_status == libc::SZOMB {
            continue;
        }
        let process = SlotProcess { pid, start };
        match marked(pid, mark.as_bytes(), &mut data) {
            Ok(Marker::Present) => {
                members.insert(pid);
                found.push(process);
            }
            Ok(Marker::NoEnvironment) => hidden.push(Row {
                process,
                parent: task.pbi_ppid,
                group: task.pbi_pgid,
                session: super::Task::session(pid).unwrap_or(0),
            }),
            Ok(Marker::Absent) | Err(_) => {}
        }
    }
    let inside: HashMap<u32, bool> = hidden
        .iter()
        .map(|row| {
            let alone = row.parent == 1 || row.parent == own;
            let pid = row.process.pid;
            (
                pid,
                alone && folder(pid).is_some_and(|f| f.starts_with(place)),
            )
        })
        .collect();
    // A child can be listed before its parent.
    loop {
        let before = found.len();
        hidden.retain(|row| {
            let belongs = inside[&row.process.pid]
                || [row.parent, row.group, row.session]
                    .iter()
                    .any(|pid| members.contains(pid));
            if belongs {
                members.insert(row.process.pid);
                found.push(row.process);
            }
            !belongs
        });
        if found.len() == before {
            return Ok(found);
        }
    }
}

/// The folder a process runs in, without links.
fn folder(pid: u32) -> Option<PathBuf> {
    // SAFETY: proc_vnodepathinfo contains only integers and byte arrays.
    let mut paths: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = size_of::<libc::proc_vnodepathinfo>() as i32;
    // SAFETY: the buffer is writable for exactly size bytes.
    let n = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            (&raw mut paths).cast(),
            size,
        )
    };
    if n != size {
        return None;
    }
    let path: Vec<u8> = paths
        .pvi_cdir
        .vip_path
        .iter()
        .flatten()
        .map(|&c| c as u8)
        .take_while(|&c| c != 0)
        .collect();
    (!path.is_empty()).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&path)))
}
