//! Best-effort supervision for trusted development commands. Darwin has no
//! subreaper or pidfd. A detached orphan that cleared the marker or changed
//! user before discovery can escape, and PID reuse between the final identity
//! check and kill cannot be excluded. This is not a confinement boundary.

use std::collections::{HashMap, HashSet};
use std::io;
use std::mem::{size_of, size_of_val};
use std::time::{Duration, Instant};

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid macOS process listing")
}

fn info(pid: u32) -> io::Result<libc::proc_bsdinfo> {
    if !(2..=i32::MAX as u32).contains(&pid) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: proc_bsdinfo contains only integers and byte arrays.
    let mut task: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: the buffer is writable for exactly size bytes. Request
    // zombies too, since the parent may still be waiting to reap this PID.
    let n = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            1,
            (&raw mut task).cast(),
            size,
        )
    };
    if n <= 0 {
        return Err(io::Error::last_os_error());
    }
    if n != size || task.pbi_pid != pid {
        return Err(invalid());
    }
    Ok(task)
}

fn timestamp(task: &libc::proc_bsdinfo) -> io::Result<u64> {
    if task.pbi_start_tvusec >= 1_000_000 || task.pbi_start_tvsec == 0 {
        return Err(invalid());
    }
    task.pbi_start_tvsec
        .checked_mul(1_000_000)
        .and_then(|sec| sec.checked_add(task.pbi_start_tvusec))
        .ok_or_else(invalid)
}

pub(super) fn started(pid: u32) -> io::Result<u64> {
    timestamp(&info(pid)?)
}

fn listed() -> io::Result<Vec<i32>> {
    // Leave room for processes created between sizing and filling the list.
    // SAFETY: null and zero request an estimate in units of pid_t.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return Err(invalid());
    }
    let mut pids = vec![0i32; count as usize + 128];
    let bytes = i32::try_from(size_of_val(pids.as_slice())).map_err(|_| invalid())?;
    // SAFETY: bytes is the writable size of the allocated PID array.
    let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if n <= 0 || n as usize >= pids.len() {
        return Err(invalid());
    }
    pids.truncate(n as usize);
    if !pids.contains(&(std::process::id() as i32)) || !pids.contains(&1) {
        return Err(invalid());
    }
    Ok(pids)
}

fn marked(pid: u32, marker: &[u8], data: &mut [u8]) -> io::Result<bool> {
    let mut len = data.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as i32];
    // SAFETY: the MIB and output are valid for their supplied lengths.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            data.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    parse_marker(data.get(..len).ok_or_else(invalid)?, marker)
}

fn parse_marker(bytes: &[u8], marker: &[u8]) -> io::Result<bool> {
    // KERN_PROCARGS2 returns argc, executable path, NUL padding, argv,
    // then envp. Never accept an argument containing an assignment.
    let (argc, rest) = bytes.split_first_chunk::<4>().ok_or_else(invalid)?;
    let argc = i32::from_ne_bytes(*argc);
    if argc <= 0 {
        return Err(invalid());
    }
    let path_end = rest.iter().position(|&b| b == 0).ok_or_else(invalid)?;
    let rest = &rest[path_end..];
    let argv = rest.iter().position(|&b| b != 0).ok_or_else(invalid)?;
    let mut fields = rest[argv..].split_inclusive(|&b| b == 0);
    for _ in 0..argc {
        if !fields.next().is_some_and(|arg| arg.ends_with(&[0])) {
            return Err(invalid());
        }
    }
    for field in fields {
        if field == [0] {
            break;
        }
        if field.strip_suffix(&[0]).ok_or_else(invalid)? == marker {
            return Ok(true);
        }
    }
    Ok(false)
}

fn raced() -> io::Error {
    io::Error::from_raw_os_error(libc::ESRCH)
}

fn remaining(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
struct Task {
    pid: u32,
    start: u64,
    parent: u32,
    session: u32,
    uid: u32,
}

impl Task {
    fn live(row: &libc::proc_bsdinfo) -> io::Result<Self> {
        match row.pbi_status {
            libc::SRUN | libc::SSLEEP | libc::SSTOP => {}
            libc::SZOMB => return Err(raced()),
            _ => return Err(invalid()),
        }
        // SAFETY: info validated this positive PID.
        let session = unsafe { libc::getsid(row.pbi_pid as i32) };
        if session < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            pid: row.pbi_pid,
            start: timestamp(row)?,
            parent: row.pbi_ppid,
            session: session as u32,
            uid: row.pbi_uid,
        })
    }

    fn verify(self) -> io::Result<()> {
        if Self::live(&info(self.pid)?)? != self {
            return Err(raced());
        }
        Ok(())
    }
}

struct Launch {
    pid: u32,
    start: u64,
    marker: String,
    deadline: Instant,
}

impl Launch {
    fn snapshot(&self, data: &mut [u8], known: &HashMap<u32, u64>) -> io::Result<Vec<Task>> {
        let mut tasks = HashMap::new();
        let mut seen = HashSet::new();
        // SAFETY: geteuid has no arguments.
        let uid = unsafe { libc::geteuid() };
        for raw in listed()? {
            remaining(self.deadline)?;
            let pid = u32::try_from(raw).map_err(|_| invalid())?;
            if pid < 2 {
                continue;
            }
            if !seen.insert(pid) {
                return Err(invalid());
            }
            let row = info(pid)?;
            let start = timestamp(&row)?;
            if pid == self.pid && (start != self.start || row.pbi_pgid != pid) {
                return Err(io::Error::other("worker identity changed"));
            }
            if row.pbi_status == libc::SZOMB {
                continue;
            }
            let task = Task::live(&row)?;
            if (pid == self.pid || row.pbi_pgid == self.pid) && task.session != self.pid {
                return Err(invalid());
            }
            if task.session == self.pid && start < self.start {
                return Err(invalid());
            }
            if start >= self.start {
                tasks.insert(pid, task);
            }
        }
        // A missing leader or previously identified child must really be gone.
        for &pid in known.keys().chain(std::iter::once(&self.pid)) {
            if !seen.contains(&pid) {
                match info(pid) {
                    Err(e) if e.raw_os_error() == Some(libc::ESRCH) => {}
                    Err(e) => return Err(e),
                    Ok(_) => return Err(raced()),
                }
            }
        }
        let mut children: HashMap<u32, Vec<Task>> = HashMap::new();
        let mut members = Vec::new();
        let mut included = HashSet::new();
        let mut authenticated = false;
        let leader = tasks.contains_key(&self.pid);
        for &task in tasks.values() {
            remaining(self.deadline)?;
            children.entry(task.parent).or_default().push(task);
            let original = task.session == self.pid;
            let remembered = known.get(&task.pid) == Some(&task.start);
            // Only inspect possible detached roots, the leader, or surviving
            // session members needed to authenticate a leaderless recovery.
            let inspect = task.pid == self.pid
                || (original && !leader && !authenticated)
                || (!original && task.uid == uid && !tasks.contains_key(&task.parent));
            let marked = if inspect && (!remembered || task.pid == self.pid) {
                let result = marked(task.pid, self.marker.as_bytes(), data);
                task.verify()?;
                result?
            } else {
                false
            };
            if task.pid == self.pid && !marked {
                return Err(io::Error::other("cannot verify worker launch marker"));
            }
            authenticated |= original && (marked || remembered);
            if original || marked || remembered {
                members.push(task);
                included.insert(task.pid);
            }
        }
        if !authenticated && members.iter().any(|t| t.session == self.pid) {
            return Err(io::Error::other("cannot verify surviving worker session"));
        }
        let mut index = 0;
        while index < members.len() {
            let parent = members[index];
            for &child in children.get(&parent.pid).into_iter().flatten() {
                if child.start < parent.start {
                    return Err(raced());
                }
                if included.insert(child.pid) {
                    members.push(child);
                }
            }
            index += 1;
        }
        for task in members.iter().rev() {
            remaining(self.deadline)?;
            if task.pid == std::process::id() && task.pid != self.pid {
                return Err(invalid());
            }
            task.verify()?;
        }
        Ok(members)
    }

    fn stop(&self, members: &[Task], ended: &mut bool) -> io::Result<()> {
        let parents: HashSet<_> = members.iter().map(|task| task.parent).collect();
        // Stop waiting shells before their commands can wake them. Leave
        // the leader until a fresh walk finds it alone. After a parent dies
        // only its children's parent field is expected to change.
        for leaf in [false, true] {
            for task in members {
                if parents.contains(&task.pid) == leaf
                    || (task.pid == self.pid && members.len() > 1)
                {
                    continue;
                }
                remaining(self.deadline)?;
                if task.pid == std::process::id() {
                    return Err(invalid());
                }
                let current = info(task.pid)?;
                if current.pbi_status == libc::SZOMB {
                    continue;
                }
                if timestamp(&current)? != task.start || current.pbi_uid != task.uid {
                    return Err(raced());
                }
                // SAFETY: info checked the PID and the identity was just
                // revalidated. Never target a group, launchd or this process.
                if unsafe { libc::kill(task.pid as i32, libc::SIGKILL) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                *ended = true;
            }
        }
        Ok(())
    }
}

pub(super) fn check(pid: u32, start: u64, nonce: &str, stop: bool) -> io::Result<bool> {
    walk(pid, start, nonce, stop, false)
}

/// Called by the single-threaded session leader after waiting for the shell.
/// True means background work was killed and its disappearance confirmed.
pub(super) fn cleanup(pid: u32, start: u64, nonce: &str) -> io::Result<bool> {
    walk(pid, start, nonce, true, true)
}

fn walk(pid: u32, start: u64, nonce: &str, stop: bool, inside: bool) -> io::Result<bool> {
    if !(2..=i32::MAX as u32).contains(&pid)
        || (pid == std::process::id()) != inside
        || start == 0
        || nonce.is_empty()
        || nonce.contains('\0')
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let launch = Launch {
        pid,
        start,
        marker: format!("PSYCHE_LAUNCH={nonce}"),
        deadline: Instant::now() + Duration::from_secs(1),
    };
    // SAFETY: sysconf takes only a scalar query selector.
    let max = unsafe { libc::sysconf(libc::_SC_ARG_MAX) };
    if max <= 0 {
        return Err(invalid());
    }
    let mut data = vec![0u8; max as usize];
    let mut known = HashMap::new();
    let mut empty = false;
    let mut ended = false;
    loop {
        remaining(launch.deadline)?;
        let mut members = match launch.snapshot(&mut data, &known) {
            Err(e) if e.raw_os_error() == Some(libc::ESRCH) => {
                empty = false;
                continue;
            }
            result => result?,
        };
        if inside {
            let leader = members
                .iter()
                .position(|task| task.pid == pid)
                .ok_or_else(invalid)?;
            members.swap_remove(leader);
        }
        if members.is_empty() {
            // A process can fork and exit during a walk.
            if empty {
                return Ok(inside && ended);
            }
            empty = true;
        } else {
            if !stop || Instant::now() + Duration::from_millis(50) >= launch.deadline {
                if inside {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                return Ok(true);
            }
            empty = false;
            known = members.iter().map(|t| (t.pid, t.start)).collect();
            match launch.stop(&members, &mut ended) {
                Err(e) if e.raw_os_error() == Some(libc::ESRCH) => continue,
                result => result?,
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
