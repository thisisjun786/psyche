//! Best-effort supervision for trusted development commands. Darwin has no
//! subreaper or pidfd. A detached orphan that closed the pipe before
//! discovery can escape, and PID reuse between the final identity
//! check and kill cannot be excluded. This is not a confinement boundary.

use super::Background;
use std::collections::{HashMap, HashSet};
use std::io;
use std::mem::{size_of, size_of_val};
use std::time::{Duration, Instant};

#[path = "apple_pipe.rs"]
mod pipe;

#[path = "apple_slot.rs"]
#[allow(dead_code)] // The tests that include this file use no slots.
mod slot;
pub use slot::{SlotProcess, slot_processes};

#[cfg(test)]
#[path = "apple_ownership.rs"]
mod ownership;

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

#[derive(Debug, PartialEq)]
enum Marker {
    Present,
    Absent,
    NoEnvironment,
}

fn marked(pid: u32, marker: &[u8], data: &mut [u8]) -> io::Result<Marker> {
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

#[derive(Debug)]
struct AmbiguousMarker;

impl std::fmt::Display for AmbiguousMarker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("launch marker may be an argument")
    }
}

impl std::error::Error for AmbiguousMarker {}

fn parse_marker(bytes: &[u8], marker: &[u8]) -> io::Result<Marker> {
    // KERN_PROCARGS2 returns argc, executable path, NUL padding, argv,
    // then envp. Never accept an argument containing an assignment.
    let (argc, rest) = bytes.split_first_chunk::<4>().ok_or_else(invalid)?;
    let argc = i32::from_ne_bytes(*argc);
    if argc <= 0 {
        return Err(invalid());
    }
    let path_end = rest.iter().position(|&b| b == 0).ok_or_else(invalid)?;
    let rest = &rest[path_end + 1..];
    let argv = rest.iter().position(|&b| b != 0).ok_or_else(invalid)?;
    let mut fields = rest[argv..].split_inclusive(|&b| b == 0);
    // The leading NULs may include empty arguments. Only fields beyond
    // the latest possible argv boundary can authenticate a launch.
    for remaining in (1..=argc as usize).rev() {
        let arg = fields
            .next()
            .and_then(|a| a.strip_suffix(&[0]))
            .ok_or_else(invalid)?;
        if arg == marker && remaining <= argv {
            return Err(io::Error::other(AmbiguousMarker));
        }
    }
    // XNU sysctl_procargsx can end the reply exactly at argv for a
    // restricted executable. A readable but different environment is
    // distinct from this case, as are syscall errors and ambiguous argv.
    let mut result = Marker::NoEnvironment;
    for field in fields {
        result = Marker::Absent;
        if field == [0] {
            break;
        }
        if field.strip_suffix(&[0]).ok_or_else(invalid)? == marker {
            return Ok(Marker::Present);
        }
    }
    Ok(result)
}

// libc lacks kinfo_proc. These offsets belong to its fixed 64-bit layout in
// sys/sysctl.h. Any other answer means the process still counts as attached.
fn ignores_hangup(pid: u32) -> bool {
    const SIZE: usize = 648;
    const PID: usize = 40;
    const IGNORED: usize = 232;
    let mut row = [0u8; SIZE];
    let mut len = SIZE;
    let mut mib = [
        libc::CTL_KERN,
        libc::KERN_PROC,
        libc::KERN_PROC_PID,
        pid as i32,
    ];
    // SAFETY: the MIB and output are valid for their supplied lengths.
    let result = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            row.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    let field = |at: usize| u32::from_ne_bytes(row[at..at + 4].try_into().unwrap());
    result == 0
        && len == SIZE
        && field(PID) == pid
        && field(IGNORED) & (1 << (libc::SIGHUP - 1)) != 0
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
    fn session(pid: u32) -> io::Result<u32> {
        let pid = i32::try_from(pid).map_err(|_| invalid())?;
        // SAFETY: getsid takes a scalar PID from the process listing.
        u32::try_from(unsafe { libc::getsid(pid) }).map_err(|_| io::Error::last_os_error())
    }

    fn live(row: &libc::proc_bsdinfo) -> io::Result<Self> {
        match row.pbi_status {
            libc::SRUN | libc::SSLEEP | libc::SSTOP => {}
            libc::SIDL | libc::SZOMB => return Err(raced()),
            _ => return Err(invalid()),
        }
        Ok(Self {
            pid: row.pbi_pid,
            start: timestamp(row)?,
            parent: row.pbi_ppid,
            session: Self::session(row.pbi_pid)?,
            uid: row.pbi_uid,
        })
    }

    fn verify(self) -> io::Result<()> {
        if Self::live(&info(self.pid)?)? != self {
            return Err(raced());
        }
        Ok(())
    }

    /// Whether this process left the command on purpose.
    fn apart(self, leader: u32) -> io::Result<bool> {
        Ok(
            self.session != leader
                || info(self.pid)?.pbi_pgid != leader
                || ignores_hangup(self.pid),
        )
    }

    // The global walk may lack even the parent field of an unreadable
    // process. Check each authenticated parent's children independently.
    fn check_children(self, included: &HashSet<u32>, buffer: &mut [i32]) -> io::Result<()> {
        let bytes = i32::try_from(size_of_val(buffer)).map_err(|_| invalid())?;
        // SAFETY: the buffer is writable for bytes and the parent PID was verified.
        let n =
            unsafe { libc::proc_listchildpids(self.pid as i32, buffer.as_mut_ptr().cast(), bytes) };
        let count = usize::try_from(n).map_err(|_| io::Error::last_os_error())?;
        if count >= buffer.len() {
            return Err(raced());
        }
        for &raw in &buffer[..count] {
            let pid = u32::try_from(raw).map_err(|_| invalid())?;
            if !included.contains(&pid) && info(pid)?.pbi_status != libc::SZOMB {
                return Err(raced());
            }
        }
        Ok(())
    }
}

#[derive(PartialEq)]
enum Mode {
    List,
    Inspect,
    Stop,
}

struct Launch {
    pid: u32,
    start: u64,
    marker: String,
    deadline: Instant,
    writer: Option<pipe::Endpoints>,
    mode: Mode,
}

struct Snapshot {
    members: Vec<Task>,
    programs: Vec<Task>,
}

fn program_name(bytes: &[libc::c_char]) -> String {
    let name: Vec<_> = bytes
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    let text = String::from_utf8_lossy(&name);
    let text = text.trim();
    if text.is_empty() {
        return "unknown".into();
    }
    text.replace(
        |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'),
        "?",
    )
}

fn report_programs(programs: Vec<Task>) {
    use std::io::Write;

    // Reserve space in the parent's 4096-byte metadata buffer for the
    // foreground exit status and the background cleanup note.
    let mut notes = String::new();
    for task in programs {
        let Ok(row) = info(task.pid) else { continue };
        if Task::live(&row).ok() != Some(task) {
            continue;
        }
        let name = if row.pbi_name[0] == 0 {
            program_name(&row.pbi_comm)
        } else {
            program_name(&row.pbi_name)
        };
        let note = format!(
            "\nProgram started by this command is still running (pid {}, {name}).",
            task.pid
        );
        if notes.len() + note.len() > 3840 {
            notes.push_str("\nAdditional programs omitted.");
            break;
        }
        notes.push_str(&note);
    }
    let _ = io::stderr().write_all(notes.as_bytes());
}

impl Launch {
    // XNU reserves the SID while any group in the session survives.
    // A later leaderless session could reuse it after the original ended.
    // This evidence is only for display, never for reopening or signaling.
    fn can_list_session(&self, members: &[Task], uid: u32, no_environment: bool) -> bool {
        self.mode == Mode::List
            && no_environment
            && members
                .iter()
                .all(|t| t.pid != self.pid && t.uid == uid && t.start >= self.start)
    }

    fn snapshot(&self, data: &mut [u8], known: &HashMap<u32, u64>) -> io::Result<Snapshot> {
        let rows = listed()?.into_iter().filter(|&pid| pid > 1).map(|raw| {
            let pid = raw as u32;
            (pid, info(pid))
        });
        self.collect(known, rows, |task| {
            marked(task.pid, self.marker.as_bytes(), data)
        })
    }

    fn collect(
        &self,
        known: &HashMap<u32, u64>,
        rows: impl Iterator<Item = (u32, io::Result<libc::proc_bsdinfo>)>,
        mut marker: impl FnMut(Task) -> io::Result<Marker>,
    ) -> io::Result<Snapshot> {
        let mut tasks = HashMap::new();
        let mut seen = HashSet::new();
        let mut uncertain_parents = HashSet::new();
        // SAFETY: geteuid has no arguments.
        let uid = unsafe { libc::geteuid() };
        for (pid, row) in rows {
            remaining(self.deadline)?;
            let required = pid == self.pid || known.contains_key(&pid);
            if !seen.insert(pid) {
                return Err(invalid());
            }
            // A failed lookup alone says nothing about ownership. The SID
            // can still identify a member, even in a separate process group.
            let row = match row {
                Err(_) if !required && Task::session(pid).ok() != Some(self.pid) => continue,
                result => result?,
            };
            if pid == self.pid && (timestamp(&row)? != self.start || row.pbi_pgid != pid) {
                return Err(io::Error::other("worker identity changed"));
            }
            if row.pbi_status == libc::SZOMB {
                continue;
            }
            let task = match Task::live(&row) {
                Err(_)
                    if !required
                        && row.pbi_pgid != self.pid
                        && Task::session(pid).ok() != Some(self.pid) =>
                {
                    uncertain_parents.insert(row.pbi_ppid);
                    continue;
                }
                result => result?,
            };
            if (pid == self.pid || row.pbi_pgid == self.pid) && task.session != self.pid {
                return Err(invalid());
            }
            if known.get(&pid).is_some_and(|&start| start != task.start) {
                return Err(io::Error::other("descendant identity changed"));
            }
            if task.session == self.pid && task.start < self.start {
                return Err(invalid());
            }
            if task.start >= self.start {
                tasks.insert(pid, task);
            } else {
                uncertain_parents.insert(task.parent);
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
        let mut programs = Vec::new();
        let mut included = HashSet::new();
        let mut authenticated = false;
        let mut no_environment = true;
        let leader = tasks.contains_key(&self.pid);
        for &task in tasks.values() {
            remaining(self.deadline)?;
            children.entry(task.parent).or_default().push(task);
            let original = task.session == self.pid;
            let remembered = known.get(&task.pid) == Some(&task.start);
            let holds_pipe =
                !original && !remembered && self.writer.is_some_and(|w| w.held_by(task.pid));
            // Only inspect possible detached roots, the leader, or surviving
            // session members needed to authenticate a leaderless recovery.
            let inspect = task.pid == self.pid
                || (original && !leader && !authenticated)
                // A verified live leader suffices for recovery inspection.
                || (!original
                    && (self.mode == Mode::Stop || !leader)
                    && task.uid == uid
                    && !tasks.contains_key(&task.parent));
            let marked = if inspect && !remembered && !holds_pipe {
                // A positive match is verified with all the other members
                // below. A failed probe of an unrelated root proves nothing.
                match marker(task) {
                    Err(e)
                        if !original && !e.get_ref().is_some_and(|e| e.is::<AmbiguousMarker>()) =>
                    {
                        false
                    }
                    Err(error) => {
                        // An exiting leader can lose its arguments before
                        // disappearing. Retry only if its identity raced.
                        task.verify()?;
                        return Err(error);
                    }
                    Ok(found) => {
                        if original {
                            no_environment &= found == Marker::NoEnvironment;
                        }
                        found == Marker::Present
                    }
                }
            } else {
                false
            };
            if task.pid == self.pid && !marked && !remembered {
                return Err(io::Error::other("cannot verify worker launch marker"));
            }
            authenticated |= original && (marked || remembered);
            if original || remembered || holds_pipe {
                members.push(task);
                included.insert(task.pid);
            } else if marked {
                // An application launched via another service can inherit
                // the environment without belonging to our tree. Never
                // seed ancestry or remembered identities from this alone.
                programs.push(task);
            }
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
        if !authenticated
            && members.iter().any(|t| t.session == self.pid)
            && !self.can_list_session(&members, uid, no_environment)
        {
            return Err(io::Error::other("cannot verify surviving worker session"));
        }
        let mut buffer = vec![0; seen.len() + 128];
        for task in members.iter().rev() {
            remaining(self.deadline)?;
            if task.pid == std::process::id() && task.pid != self.pid {
                return Err(invalid());
            }
            task.verify()?;
            if uncertain_parents.contains(&task.pid) {
                return Err(raced());
            }
            task.check_children(&included, &mut buffer)?;
        }
        Ok(Snapshot { members, programs })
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
                if task.pid == self.pid && pipe::supervising(task.pid)? {
                    continue;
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
    walk(pid, start, nonce, stop, false, None).map(|left| left.ended)
}

/// Called by the single-threaded session leader after waiting for the shell.
/// Ended means background work was killed and its disappearance confirmed.
pub(super) fn cleanup(
    pid: u32,
    start: u64,
    nonce: &str,
    keep: bool,
    reader: io::PipeReader,
) -> io::Result<Background> {
    walk(pid, start, nonce, true, keep, Some(reader))
}

fn prepare(
    pid: u32,
    start: u64,
    nonce: &str,
    mode: Mode,
    inside: bool,
) -> io::Result<(Launch, Vec<u8>)> {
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
        writer: None,
        mode,
    };
    Ok((launch, arguments()?))
}

/// Room for the arguments and environment of any process.
fn arguments() -> io::Result<Vec<u8>> {
    // SAFETY: sysconf takes only a scalar query selector.
    let max = unsafe { libc::sysconf(libc::_SC_ARG_MAX) };
    if max <= 0 {
        return Err(invalid());
    }
    Ok(vec![0u8; max as usize])
}

pub(super) fn survivors(pid: u32, start: u64, nonce: &str) -> io::Result<Vec<(u32, String)>> {
    use std::os::unix::ffi::OsStrExt;
    let (launch, mut data) = prepare(pid, start, nonce, Mode::List, false)?;
    let mut scan = || {
        launch
            .snapshot(&mut data, &HashMap::new())
            .map(|s| s.members)
    };
    let mut members = scan()?;
    if members.is_empty() {
        members = scan()?;
    }
    let mut names = Vec::new();
    for task in &members {
        remaining(launch.deadline)?;
        if task.pid == pid {
            continue;
        }
        let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: path is writable for the supplied size. Recheck identity below.
        let n = unsafe {
            libc::proc_pidpath(task.pid as i32, path.as_mut_ptr().cast(), path.len() as u32)
        };
        if n <= 0 || n as usize >= path.len() {
            return Err(invalid());
        }
        task.verify()?;
        let path = std::ffi::OsStr::from_bytes(&path[..n as usize]);
        names.push((task.pid, super::basename(path.as_ref())?));
    }
    if names.is_empty() && !members.is_empty() {
        return Err(io::Error::other("worker still active"));
    }
    Ok(names)
}

// Without a reader, `ended` means the launch is still alive.
fn walk(
    pid: u32,
    start: u64,
    nonce: &str,
    stop: bool,
    keep: bool,
    mut reader: Option<io::PipeReader>,
) -> io::Result<Background> {
    let inside = reader.is_some();
    let mode = if stop { Mode::Stop } else { Mode::Inspect };
    let (mut launch, mut data) = prepare(pid, start, nonce, mode, inside)?;
    let settled = Instant::now() + super::DETACH;
    if keep {
        launch.deadline += super::DETACH;
    }
    let mut known = HashMap::new();
    let mut empty = false;
    let mut ended = false;
    loop {
        remaining(launch.deadline)?;
        if let Some(reader) = &mut reader
            && launch.writer.is_none()
            && !pipe::eof(reader, launch.deadline)?
        {
            launch.writer = Some(pipe::Endpoints::writer(reader)?);
        }
        let Snapshot {
            mut members,
            programs,
        } = match launch.snapshot(&mut data, &known) {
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
        let mut kept = false;
        if keep {
            let rows = members
                .iter()
                .map(|task| Ok((task.pid, task.parent, task.apart(pid)?)))
                .collect::<io::Result<Vec<_>>>();
            let rows = match rows {
                Err(e) if e.raw_os_error() == Some(libc::ESRCH) => {
                    empty = false;
                    continue;
                }
                result => result?,
            };
            let apart = super::detached(pid, &rows);
            kept = !apart.is_empty();
            members.retain(|task| !apart.contains(&task.pid));
            if !members.is_empty() && Instant::now() < settled {
                empty = false;
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
        }
        if members.is_empty() {
            if let Some(reader) = &mut reader
                && !kept
                && !pipe::eof(reader, launch.deadline)?
            {
                return Err(io::Error::other("unidentified shell pipe writer"));
            }
            // A process can fork and exit during a walk.
            if empty {
                if inside {
                    report_programs(programs);
                }
                return Ok(Background {
                    ended: inside && ended,
                    kept,
                });
            }
            empty = true;
        } else {
            if !stop || Instant::now() + Duration::from_millis(50) >= launch.deadline {
                if inside {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                return Ok(Background { ended: true, kept });
            }
            empty = false;
            known.extend(members.iter().map(|t| (t.pid, t.start)));
            match launch.stop(&members, &mut ended) {
                Err(e) if e.raw_os_error() == Some(libc::ESRCH) => continue,
                result => result?,
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch() -> Launch {
        Launch {
            pid: i32::MAX as u32,
            start: 1,
            marker: String::from("PSYCHE_LAUNCH=test"),
            deadline: Instant::now() + Duration::from_secs(1),
            writer: None,
            mode: Mode::Stop,
        }
    }

    #[test]
    fn inaccessible_foreign_pid_does_not_block_exit() {
        let pid = std::process::id();
        let rows = || std::iter::once((pid, Err(io::Error::from_raw_os_error(libc::EPERM))));
        let launch = launch();
        let known = HashMap::from([(pid, started(pid).unwrap())]);
        assert!(
            launch
                .collect(&known, rows(), |_| Ok(Marker::Absent))
                .is_err()
        );
        assert!(
            launch
                .collect(&HashMap::new(), rows(), |_| Ok(Marker::Absent))
                .unwrap()
                .members
                .is_empty()
        );
    }

    #[test]
    fn unrelated_exit_does_not_restart_the_scan() {
        let rows = std::iter::once((std::process::id(), Err(raced())));
        assert!(
            launch()
                .collect(&HashMap::new(), rows, |_| Ok(Marker::Absent))
                .unwrap()
                .members
                .is_empty()
        );
    }

    #[test]
    fn initializing_foreign_process_does_not_hide_exit() {
        let pid = std::process::id();
        let mut row = info(pid).unwrap();
        row.pbi_status = libc::SIDL;
        let rows = std::iter::once((pid, Ok(row)));
        assert!(
            launch()
                .collect(&HashMap::new(), rows, |_| Ok(Marker::Absent))
                .unwrap()
                .members
                .is_empty()
        );
    }

    #[test]
    fn unreadable_detached_candidate_does_not_restart_the_scan() {
        let pid = std::process::id();
        for code in [libc::EIO, libc::ESRCH, libc::EPERM] {
            let rows = std::iter::once((pid, info(pid)));
            let members = launch().collect(&HashMap::new(), rows, |_| {
                Err(io::Error::from_raw_os_error(code))
            });
            assert!(members.unwrap().members.is_empty());
        }
    }

    #[test]
    fn exiting_leader_is_rechecked_when_marker_read_fails() {
        use std::io::Read;
        use std::process::{Command, Stdio};

        let mut child = Command::new("python3")
            .args([
                "-c",
                "import os; os.setsid(); os.write(1,b'x'); os.read(0,1)",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdout.take().unwrap().read_exact(&mut [0]).unwrap();
        let pid = child.id();
        let start = started(pid).unwrap();
        let launch = Launch {
            pid,
            start,
            ..launch()
        };
        let rows = std::iter::once((pid, info(pid)));
        let result = launch.collect(&HashMap::new(), rows, |_| {
            assert!(child.wait().unwrap().success());
            Err(io::Error::from_raw_os_error(libc::EINVAL))
        });
        assert_eq!(result.err().unwrap().raw_os_error(), Some(libc::ESRCH));
    }

    #[test]
    fn missing_live_child_prevents_confirmation() {
        use std::process::{Command, Stdio};

        let parent = Task::live(&info(std::process::id()).unwrap()).unwrap();
        let mut child = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let result = parent.check_children(&HashSet::new(), &mut [0; 128]);
        assert!(child.wait().unwrap().success());
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::ESRCH));
    }
}
