//! The dedicated session leader must be a trusted subreaper until all children
//! exit. This preserves ancestry across setsid, double forks and reparenting.
//! Recovery requires the same PID namespace and a complete procfs view.
//! After unexpected leader death only the original session and its attached
//! descendants can be traced. A surviving session member must authenticate
//! the launch before a stop. Only macOS read-only listings can include
//! candidates without this proof. Detached orphans adopted elsewhere cannot
//! be identified from this interface. The supervisor lifetime contract is essential.
//!
//! Linux pidfds bind signals to the tasks we checked. Other platforms fail
//! closed until they have an equivalent identity-safe signalling mechanism.
//! The deadline bounds retries, not time spent inside a blocked kernel call.

use std::io;

pub(crate) fn started(pid: u32) -> io::Result<u64> {
    platform::started(pid)
}

/// True means live. Only a confirmed exit permits outcome reconciliation.
pub(crate) fn inspect(pid: u32, start: u64, nonce: &str) -> io::Result<bool> {
    platform::check(pid, start, nonce, false)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn survivors(pid: u32, start: u64, nonce: &str) -> io::Result<Vec<(u32, String)>> {
    if start == 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut names = platform::survivors(pid, start, nonce)?;
    names.sort_unstable_by_key(|entry| entry.0);
    Ok(names)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn basename(path: &std::path::Path) -> io::Result<String> {
    let name = path.file_name().ok_or(io::ErrorKind::InvalidData)?;
    Ok(name.to_string_lossy().replace(
        |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'),
        "?",
    ))
}

/// True means gone, false means survivors, errors mean uncertain.
pub(crate) fn stop(pid: u32, start: u64, nonce: &str) -> io::Result<bool> {
    platform::check(pid, start, nonce, true).map(|alive| !alive)
}

/// What the tree of a live leader does right now, for a guess about whether it
/// is stuck. This never authorizes a signal.
pub(crate) fn activity(pid: u32, start: u64) -> io::Result<crate::idle::Activity> {
    #[cfg(target_os = "linux")]
    return platform::activity(pid, start);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (pid, start);
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// What cleanup found after a shell ended on its own.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Background {
    /// We killed leftover work.
    pub ended: bool,
    /// Detached work continues. Only possible when the caller asked for it.
    pub kept: bool,
}

/// A job may need a moment to detach after its shell has already exited.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const DETACH: std::time::Duration = std::time::Duration::from_millis(500);

/// Processes that left the command on purpose, with everything they started.
/// Rows hold a process, its parent and whether it detached by itself.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn detached(leader: u32, rows: &[(u32, u32, bool)]) -> std::collections::HashSet<u32> {
    let mut kept: std::collections::HashSet<_> = rows
        .iter()
        .filter(|(pid, _, apart)| *apart && *pid != leader)
        .map(|(pid, ..)| *pid)
        .collect();
    loop {
        let before = kept.len();
        for (pid, parent, _) in rows {
            if *pid != leader && kept.contains(parent) {
                kept.insert(*pid);
            }
        }
        if kept.len() == before {
            return kept;
        }
    }
}

/// Called by the worker after reaping its shell. With `keep`, processes in a
/// session or group of their own, or that ignore hangups, continue.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn cleanup(
    pid: u32,
    nonce: &str,
    keep: bool,
    #[cfg(target_os = "macos")] reader: io::PipeReader,
) -> io::Result<Background> {
    if pid != std::process::id() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // A subreaper can still prove that its last child exited when procfs
    // remains inaccessible, for example after descriptor exhaustion.
    #[cfg(target_os = "linux")]
    if platform::reap(std::time::Instant::now() + std::time::Duration::from_secs(1))? {
        return Ok(Background::default());
    }
    platform::cleanup(
        pid,
        started(pid)?,
        nonce,
        keep,
        #[cfg(target_os = "macos")]
        reader,
    )
}

#[cfg(target_os = "macos")]
#[path = "apple.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[allow(unused_imports)] // The tests that include this file use no slots.
pub use platform::{SlotProcess, slot_processes};

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod platform {
    use std::io;

    pub(super) fn started(_: u32) -> io::Result<u64> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn check(_: u32, _: u64, _: &str, _: bool) -> io::Result<bool> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::collections::{HashMap, HashSet};
    use std::fs;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::FileTypeExt;
    use std::time::{Duration, Instant};

    #[derive(Debug, PartialEq)]
    struct Task {
        pid: u32,
        parent: u32,
        group: u32,
        session: u32,
        start: u64,
        dead: bool,
        stopped: bool,
    }

    fn malformed() -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, "invalid process listing")
    }

    fn parse(pid: u32, data: &[u8]) -> io::Result<Task> {
        // comm can contain spaces, parentheses, newlines and non-UTF-8.
        let end = data
            .iter()
            .rposition(|&b| b == b')')
            .ok_or_else(malformed)?;
        if !data.starts_with(format!("{pid} (").as_bytes()) {
            return Err(malformed());
        }
        let tail = std::str::from_utf8(&data[end + 1..]).map_err(|_| malformed())?;
        let mut fields = tail.split_ascii_whitespace();
        let state = fields.next();
        let dead = match state {
            Some("Z" | "X" | "x") => true,
            Some(state) if state.len() == 1 => false,
            _ => return Err(malformed()),
        };
        let parent = fields.next().ok_or_else(malformed)?;
        let group = fields.next().ok_or_else(malformed)?;
        let session = fields.next().ok_or_else(malformed)?;
        // A zombie thread-group leader can still have executing siblings.
        let threads = fields.nth(13).ok_or_else(malformed)?;
        // Field 22 is starttime in clock ticks since boot.
        let start = fields
            .nth(1)
            .ok_or_else(malformed)?
            .parse()
            .map_err(|_| malformed())?;
        // During release_task, procfs can still return a row after the last
        // thread and both PID links have been detached. State can still be R.
        if (parent, group, session, threads) == ("0", "-1", "-1", "0") {
            return Err(io::Error::from_raw_os_error(libc::ESRCH));
        }
        Ok(Task {
            pid,
            parent: parent.parse().map_err(|_| malformed())?,
            group: group.parse().map_err(|_| malformed())?,
            session: session.parse().map_err(|_| malformed())?,
            start,
            dead: dead && threads == "1",
            stopped: state == Some("T"),
        })
    }

    fn stat(pid: u32) -> io::Result<Task> {
        parse(pid, &fs::read(format!("/proc/{pid}/stat"))?)
    }

    pub(super) fn started(pid: u32) -> io::Result<u64> {
        Ok(stat(pid)?.start)
    }

    fn vanished(e: &io::Error) -> bool {
        matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH))
    }

    fn pin(pid: u32) -> io::Result<OwnedFd> {
        // SAFETY: scalar arguments only. Success transfers one new descriptor.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the descriptor above has no other owner.
        Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
    }

    fn signal(fd: &OwnedFd, sig: i32) -> io::Result<bool> {
        // SAFETY: the fd stays open and null requests kernel-provided siginfo.
        let result = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                fd.as_raw_fd(),
                sig,
                std::ptr::null::<libc::siginfo_t>(),
                0u32,
            )
        };
        if result == 0 {
            return Ok(true);
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::ESRCH) {
            return Ok(false);
        }
        Err(e)
    }

    struct Launch {
        pid: u32,
        start: u64,
        marker: String,
    }

    impl Launch {
        fn member(&self, task: &Task) -> io::Result<bool> {
            if task.pid != self.pid && task.group != self.pid && task.session != self.pid {
                return Ok(false);
            }
            if task.session != self.pid
                || task.start < self.start
                || (task.pid == self.pid && (task.start != self.start || task.group != self.pid))
            {
                return Err(io::Error::other("worker identity changed"));
            }
            Ok(true)
        }

        fn marked(&self, env: &[u8]) -> bool {
            // A short read can end in the middle of a longer field.
            env.split_inclusive(|&b| b == 0)
                .any(|field| field.strip_suffix(&[0]) == Some(self.marker.as_bytes()))
        }

        // Build a forest breadth first. A live leader is the only root. In
        // recovery without a leader, start with the original session instead.
        fn descendants<'a>(&self, tasks: &'a HashMap<u32, Task>) -> io::Result<Vec<&'a Task>> {
            let leader = tasks.get(&self.pid).is_some_and(|task| !task.dead);
            let mut children: HashMap<u32, Vec<&Task>> = HashMap::new();
            let mut members = Vec::new();
            let mut seen = HashSet::new();
            for task in tasks.values() {
                let original = self.member(task)?;
                if task.dead {
                    continue;
                }
                children.entry(task.parent).or_default().push(task);
                if original && (!leader || task.pid == self.pid) {
                    members.push(task);
                    seen.insert(task.pid);
                }
            }
            let mut index = 0;
            while index < members.len() {
                let parent = members[index];
                for &child in children.get(&parent.pid).into_iter().flatten() {
                    if child.start < parent.start {
                        return Err(io::Error::from_raw_os_error(libc::ESRCH));
                    }
                    if seen.insert(child.pid) {
                        members.push(child);
                    }
                }
                index += 1;
            }
            if tasks
                .values()
                .any(|t| !t.dead && t.session == self.pid && !seen.contains(&t.pid))
            {
                // Reparenting raced the walk. Never treat a partial tree as empty.
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(members)
        }

        fn snapshot(
            &self,
            deadline: Instant,
            previous: &HashMap<u32, u64>,
            internal: bool,
        ) -> io::Result<Vec<(Task, OwnedFd)>> {
            self.walk(deadline, previous, internal, &mut false)
        }

        fn walk(
            &self,
            deadline: Instant,
            previous: &HashMap<u32, u64>,
            internal: bool,
            retry_marker: &mut bool,
        ) -> io::Result<Vec<(Task, OwnedFd)>> {
            #[cfg(test)]
            tests::begin_walk();
            let mut tasks = HashMap::new();
            let mut zombies = false;
            for item in fs::read_dir("/proc")? {
                if Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                let name = item?.file_name();
                let Ok(pid) = name.to_string_lossy().parse::<u32>() else {
                    continue;
                };
                let task = match stat(pid) {
                    Ok(task) => task,
                    Err(e) if vanished(&e) => continue,
                    Err(e) => return Err(e),
                };
                zombies |= task.dead && task.group == self.pid;
                tasks.insert(pid, task);
            }
            if !tasks.contains_key(&std::process::id()) {
                return Err(malformed());
            }
            if internal && !tasks.get(&self.pid).is_some_and(|task| !task.dead) {
                return Err(malformed());
            }
            let tree = self.descendants(&tasks)?;
            let present: HashSet<_> = tree.iter().map(|task| task.pid).collect();
            // A previously observed detached child can lose its parent edge
            // during a walk or on unexpected subreaper death. Do not mistake
            // that for exit or signal a process on stale ancestry alone.
            for (pid, start) in previous {
                if !present.contains(pid) {
                    match stat(*pid) {
                        Ok(task) if !task.dead && task.start == *start => {
                            if tasks.get(&self.pid).is_some_and(|task| !task.dead) {
                                return Err(io::Error::from_raw_os_error(libc::ESRCH));
                            }
                            return Err(io::Error::other("worker lost a live descendant"));
                        }
                        Err(e) if !vanished(&e) => return Err(e),
                        _ => {}
                    }
                }
            }
            let mut members = Vec::new();
            // Validate children before parents, so each freshly read parent
            // link leads to a process that still exists when we verify it.
            for task in tree.into_iter().rev() {
                if Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                if task.pid == std::process::id() && !internal {
                    return Err(io::Error::other("worker tree includes its caller"));
                }
                let fd = pin(task.pid)?;
                let current = stat(task.pid)?;
                if &current != task || !signal(&fd, 0)? {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                members.push((current, fd));
            }
            if members.is_empty() {
                if !zombies {
                    // SAFETY: signal zero only queries whether the group exists.
                    let result = unsafe { libc::kill(-(self.pid as i32), 0) };
                    if result == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
                    {
                        return Err(io::Error::other("process group missing from listing"));
                    }
                }
                return Ok(Vec::new());
            }

            // Authenticate *after* pinning all candidates. A live leader must
            // match even if a descendant happens to carry the expected marker.
            let leader = members.iter().any(|(task, _)| task.pid == self.pid);
            for (task, fd) in &members {
                if task.session != self.pid || (leader && task.pid != self.pid) {
                    continue;
                }
                let pid = task.pid;
                let env = environment(pid).inspect_err(|e| {
                    *retry_marker = e.raw_os_error() == Some(libc::EACCES);
                })?;
                if &stat(pid)? != task || !signal(fd, 0)? {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                if self.marked(&env) {
                    return Ok(members);
                }
                // An exiting leader can lose its environment before stat
                // reports a zombie. A previous match permits another walk,
                // never a signal or a conclusion that the tree is gone.
                if !internal && pid == self.pid && previous.get(&pid) == Some(&task.start) {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    std::thread::sleep(Duration::from_millis(5).min(remaining));
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
            }
            // An exiting command can return an empty or partial environment
            // even on the first walk after its leader died. No length proves
            // that the marker is absent. Discard all candidates on failure.
            *retry_marker = true;
            Err(io::Error::other("cannot verify worker launch marker"))
        }
    }

    fn environment(pid: u32) -> io::Result<Vec<u8>> {
        #[cfg(test)]
        if let Some(result) = tests::next_read(pid) {
            return result;
        }
        fs::read(format!("/proc/{pid}/environ"))
    }

    fn leaves<'a>(leader: u32, tasks: impl Iterator<Item = &'a Task> + Clone) -> HashSet<u32> {
        let parents: HashSet<_> = tasks.clone().map(|task| task.parent).collect();
        let count = tasks.clone().count();
        tasks
            .filter(|task| !parents.contains(&task.pid) && (task.pid != leader || count == 1))
            .map(|task| task.pid)
            .collect()
    }

    // Close the last-fork race. A leader seen alone in a non-atomic listing
    // could still be launching the shell, or have adopted a child mid-walk.
    // Pause it briefly and check the kernel's per-thread child lists. Resume
    // on every inconclusive path so it can continue adopting and reaping.
    fn finish_leader(task: &Task, fd: &OwnedFd) -> io::Result<()> {
        if !task.stopped && !signal(fd, libc::SIGSTOP)? {
            return Ok(());
        }
        let result = (|| -> io::Result<bool> {
            if !task.stopped {
                std::thread::sleep(Duration::from_millis(2));
            }
            let mut leader_seen = false;
            for entry in fs::read_dir(format!("/proc/{}/task", task.pid))? {
                let entry = entry?;
                let tid = entry
                    .file_name()
                    .to_string_lossy()
                    .parse::<u32>()
                    .map_err(|_| malformed())?;
                let thread = parse(tid, &fs::read(entry.path().join("stat"))?)?;
                if !thread.stopped || !fs::read(entry.path().join("children"))?.is_empty() {
                    return Ok(false);
                }
                leader_seen |= tid == task.pid;
            }
            let current = stat(task.pid)?;
            if !leader_seen || !current.stopped || current.start != task.start {
                return Ok(false);
            }
            signal(fd, libc::SIGKILL)
        })();
        if !task.stopped && !matches!(result, Ok(true)) {
            signal(fd, libc::SIGCONT)?;
        }
        result.map(|_| ())
    }

    fn stop_tree(leader: u32, members: &[(Task, OwnedFd)]) -> io::Result<bool> {
        let targets = leaves(leader, members.iter().map(|(task, _)| task));
        // Revalidate the whole chain before sending any destructive signal.
        for (task, fd) in members {
            if &stat(task.pid)? != task || !signal(fd, 0)? {
                return Ok(false);
            }
        }
        // The snapshot is reverse breadth-first. End waiting shells first:
        // killing a foreground command can wake a shell into its next write.
        // Keep the trusted subreaper until it has adopted and reaped the rest.
        let mut ended = false;
        for (task, fd) in members.iter().rev() {
            if task.pid != leader && !targets.contains(&task.pid) {
                ended |= signal(fd, libc::SIGKILL)?;
            }
        }
        for (task, fd) in members {
            if !targets.contains(&task.pid) {
                continue;
            }
            if task.pid == leader {
                if leader != std::process::id() {
                    finish_leader(task, fd)?;
                }
            } else {
                ended |= signal(fd, libc::SIGKILL)?;
            }
        }
        Ok(ended)
    }

    fn launch(pid: u32, start: u64, nonce: &str) -> io::Result<Launch> {
        if !(2..=i32::MAX as u32).contains(&pid) || nonce.is_empty() || nonce.contains('\0') {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let own_pid = std::process::id().to_string();
        if fs::read_link("/proc/self")? != std::path::Path::new(&own_pid) {
            return Err(io::Error::other("procfs PID namespace mismatch"));
        }
        Ok(Launch {
            pid,
            start,
            marker: format!("PSYCHE_LAUNCH={nonce}"),
        })
    }

    pub(super) fn survivors(pid: u32, start: u64, nonce: &str) -> io::Result<Vec<(u32, String)>> {
        let launch = launch(pid, start, nonce)?;
        let deadline = Instant::now() + Duration::from_secs(1);
        let scan = || launch.snapshot(deadline, &HashMap::new(), false);
        let mut members = scan()?;
        // As in check, require two empty walks. Never sleep or retry a race.
        if members.is_empty() {
            members = scan()?;
        }
        let mut names = Vec::new();
        for (task, fd) in &members {
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if task.pid == pid {
                continue;
            }
            let path = fs::read_link(format!("/proc/{}/exe", task.pid))?;
            if &stat(task.pid)? != task || !signal(fd, 0)? {
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
            names.push((task.pid, super::basename(&path)?));
        }
        if names.is_empty() && !members.is_empty() {
            return Err(io::Error::other("worker still active"));
        }
        Ok(names)
    }

    pub(super) fn activity(pid: u32, start: u64) -> io::Result<crate::idle::Activity> {
        let mut rows = HashMap::new();
        for entry in fs::read_dir("/proc")? {
            let Ok(id) = entry?.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            match fs::read(format!("/proc/{id}/stat")).and_then(|data| {
                let task = parse(id, &data)?;
                Ok((task, ticks(&data).ok_or_else(malformed)?))
            }) {
                Ok(row) => drop(rows.insert(id, row)),
                Err(e) if vanished(&e) => {}
                Err(e) => return Err(e),
            }
        }
        if rows.get(&pid).is_none_or(|(task, _)| task.start != start) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let mut tree = vec![pid];
        let mut index = 0;
        while let Some(&parent) = tree.get(index) {
            let children = rows
                .values()
                .filter(|(task, _)| task.parent == parent && !tree.contains(&task.pid));
            tree.extend(children.map(|(task, _)| task.pid).collect::<Vec<_>>());
            index += 1;
        }
        tree.sort_unstable();
        let mut activity = crate::idle::Activity {
            ticks: 0,
            tasks: Vec::new(),
            waits: false,
        };
        for id in tree {
            let (task, (spent, state)) = &rows[&id];
            activity.ticks += spent;
            activity.tasks.push((id, task.start));
            // The worker itself only waits for its shell.
            if id != pid && !task.dead {
                activity.waits |= *state != b'S' || !starves(id)?;
            }
        }
        Ok(activity)
    }

    /// Processor time in clock ticks and the state letter of one `stat` row.
    fn ticks(data: &[u8]) -> Option<(u64, u8)> {
        let end = data.iter().rposition(|&b| b == b')')?;
        let tail = std::str::from_utf8(&data[end + 1..]).ok()?;
        let fields: Vec<_> = tail.split_ascii_whitespace().collect();
        let spent = |at: usize| fields.get(at)?.parse::<u64>().ok();
        Some((
            spent(11)? + spent(12)?,
            *fields.first()?.as_bytes().first()?,
        ))
    }

    /// Whether every thread sleeps until a pipe of this command or a terminal
    /// gives it input, or until its own child ends. Anything else may go on by
    /// itself, such as a timer, a lock or a reply. So may a wait that the
    /// system hides.
    fn starves(pid: u32) -> io::Result<bool> {
        const PIPE: &[&str] = &["pipe_read", "pipe_wait_readable"];
        let mut piped = false;
        for thread in fs::read_dir(format!("/proc/{pid}/task"))? {
            let place = fs::read_to_string(thread?.path().join("wchan"))?;
            let pipe = PIPE.iter().any(|wait| place.contains(wait));
            piped |= pipe;
            // `futex_do_wait` is another matter.
            if place != "do_wait" && !pipe && !place.contains("n_tty_read") {
                return Ok(false);
            }
        }
        Ok(!piped || !hears_others(pid)?)
    }

    /// Whether a wait for a pipe can end without the command itself: any
    /// program can write to a pipe that has a name, and an alarm can interrupt.
    fn hears_others(pid: u32) -> io::Result<bool> {
        for file in fs::read_dir(format!("/proc/{pid}/fd"))? {
            let file = file?.path();
            if fs::metadata(&file)?.file_type().is_fifo()
                && !fs::read_link(&file)?.to_string_lossy().starts_with("pipe:")
            {
                return Ok(true);
            }
        }
        handles(pid, "SigCgt:", libc::SIGALRM)
    }

    /// Whether a mask in the status of this process has the signal.
    fn handles(pid: u32, mask: &str, signal: i32) -> io::Result<bool> {
        let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
        let mask = status.lines().find_map(|line| line.strip_prefix(mask));
        let mask = mask.and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok());
        Ok(mask.ok_or_else(malformed)? & (1 << (signal - 1)) != 0)
    }

    // Only the single-threaded subreaper may consume these statuses. ECHILD
    // rules out even a detached orphan missed by a racing directory walk.
    pub(super) fn reap(deadline: Instant) -> io::Result<bool> {
        while Instant::now() < deadline {
            // SAFETY: null discards status. Include clone children as well.
            let pid =
                unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG | libc::__WALL) };
            if pid == 0 {
                return Ok(false);
            }
            if pid < 0 {
                let error = io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::ECHILD) => return Ok(true),
                    Some(libc::EINTR) => continue,
                    _ => return Err(error),
                }
            }
        }
        Err(io::ErrorKind::TimedOut.into())
    }

    // A failed read only means the process still counts as attached.
    fn ignores_hangup(pid: u32) -> bool {
        handles(pid, "SigIgn:", libc::SIGHUP).unwrap_or(false)
    }

    pub(super) fn cleanup(
        pid: u32,
        start: u64,
        nonce: &str,
        keep: bool,
    ) -> io::Result<super::Background> {
        let launch = launch(pid, start, nonce)?;
        let settled = Instant::now() + super::DETACH;
        let deadline = settled + Duration::from_secs(1);
        let mut previous = HashMap::new();
        let mut ended = false;
        let mut quiet = false;
        while Instant::now() < deadline {
            let mut members = match launch.snapshot(deadline, &previous, true) {
                Err(e) if vanished(&e) => continue,
                result => result?,
            };
            if keep {
                let rows: Vec<_> = members
                    .iter()
                    .map(|(task, _)| {
                        let apart =
                            task.session != pid || task.group != pid || ignores_hangup(task.pid);
                        (task.pid, task.parent, apart)
                    })
                    .collect();
                let kept = super::detached(pid, &rows);
                members.retain(|(task, _)| !kept.contains(&task.pid));
                if members.len() > 1 {
                    quiet = false;
                    if Instant::now() < settled {
                        if reap(deadline)? {
                            return Ok(super::Background { ended, kept: false });
                        }
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                } else if !kept.is_empty() {
                    // A detached parent can start more work during a walk,
                    // but only an attached one could have hidden from it.
                    if quiet {
                        return Ok(super::Background { ended, kept: true });
                    }
                    quiet = true;
                }
            }
            if members.len() > 1 {
                previous = members
                    .iter()
                    .map(|(task, _)| (task.pid, task.start))
                    .collect();
                match stop_tree(pid, &members) {
                    Err(e) if vanished(&e) => continue,
                    result => ended |= result?,
                }
            }
            if reap(deadline)? {
                return Ok(super::Background { ended, kept: false });
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(io::ErrorKind::TimedOut.into())
    }

    pub(super) fn check(pid: u32, start: u64, nonce: &str, stop: bool) -> io::Result<bool> {
        let launch = launch(pid, start, nonce)?;
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut empty = false;
        let mut previous = HashMap::new();
        loop {
            // Directory walks are not atomic. Recheck for late forks and
            // require two empty walks, including when only zombies remain.
            let mut retry_marker = false;
            let members = match launch.walk(deadline, &previous, false, &mut retry_marker) {
                Err(e) if retry_marker => {
                    // Keep the same margin as the stop below. Preserve the
                    // authentication error if there is no time for a new walk.
                    if Instant::now() + Duration::from_millis(50) >= deadline {
                        return Err(e);
                    }
                    empty = false;
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(e) if vanished(&e) && Instant::now() < deadline => {
                    empty = false;
                    continue;
                }
                result => result?,
            };
            if members.is_empty() {
                if empty {
                    return Ok(false);
                }
                empty = true;
            } else {
                if !stop || Instant::now() + Duration::from_millis(50) >= deadline {
                    return Ok(true);
                }
                empty = false;
                previous = members
                    .iter()
                    .map(|(task, _)| (task.pid, task.start))
                    .collect();
                match stop_tree(pid, &members) {
                    Err(e) if vanished(&e) => continue,
                    result => {
                        result?;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        struct Reads {
            pid: u32,
            attempts: usize,
            walks: usize,
            first: Option<io::Result<Vec<u8>>>,
            always_denied: bool,
        }

        thread_local! {
            static READS: std::cell::RefCell<Option<Reads>> = const { std::cell::RefCell::new(None) };
        }

        pub(super) fn begin_walk() {
            READS.with_borrow_mut(|slot| {
                if let Some(reads) = slot {
                    reads.walks += 1;
                }
            });
        }

        pub(super) fn next_read(pid: u32) -> Option<io::Result<Vec<u8>>> {
            READS.with_borrow_mut(|slot| {
                let reads = slot.as_mut().filter(|r| r.pid == pid)?;
                reads.attempts += 1;
                if reads.always_denied {
                    return Some(Err(io::Error::from_raw_os_error(libc::EACCES)));
                }
                reads.first.take()
            })
        }

        #[test]
        fn orphan_authentication_requires_a_fresh_walk_after_an_inconclusive_read() {
            use std::io::{BufRead, BufReader};
            use std::process::{Command, Stdio};
            // The session leader exits before the first walk. The command
            // stays alive until we close its input, even if the test fails.
            let mut leader = Command::new("python3")
                .args([
                    "-c",
                    "import os,sys
os.setsid()
if os.fork(): os._exit(0)
print(os.getpid(), flush=True)
sys.stdin.read()",
                ])
                .env("PSYCHE_LAUNCH", "test")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let pid = leader.id();
            let start = started(pid).unwrap();
            let input = leader.stdin.take().unwrap();
            let mut output = BufReader::new(leader.stdout.take().unwrap());
            let mut line = String::new();
            output.read_line(&mut line).unwrap();
            let child = line.trim().parse().unwrap();
            assert!(leader.wait().unwrap().success());
            let inject = |first, always_denied| {
                READS.set(Some(Reads {
                    pid: child,
                    attempts: 0,
                    walks: 0,
                    first,
                    always_denied,
                }));
            };
            let denied = || Err(io::Error::from_raw_os_error(libc::EACCES));
            let samples = || [denied(), Ok(Vec::new()), Ok(b"PSYCHE_LAUNCH=test".to_vec())];
            for first in samples() {
                let expected = first.as_ref().err().and_then(io::Error::raw_os_error);
                inject(Some(first), false);
                let error = survivors(pid, start, "test").unwrap_err();
                assert_eq!(error.raw_os_error(), expected);
                let reads = READS.take().unwrap();
                assert_eq!((reads.walks, reads.attempts), (1, 1));
            }
            for first in samples() {
                inject(Some(first), false);
                assert!(check(pid, start, "test", false).unwrap());
                let reads = READS.take().unwrap();
                assert!(reads.walks >= 2 && reads.attempts >= 2);
            }
            inject(None, true);
            let err = check(pid, start, "test", true).unwrap_err();
            assert_eq!(err.raw_os_error(), Some(libc::EACCES));
            assert!(READS.take().unwrap().attempts >= 2);
            inject(None, false);
            let err = check(pid, start, "wrong", true).unwrap_err();
            assert_eq!(err.to_string(), "cannot verify worker launch marker");
            assert!(READS.take().unwrap().attempts >= 2);
            assert!(check(pid, start, "test", false).unwrap());
            drop(input);
        }

        fn launch() -> Launch {
            Launch {
                pid: 42,
                start: 123,
                marker: "PSYCHE_LAUNCH=abc".into(),
            }
        }

        #[test]
        fn stat_uses_kernel_field_numbers_and_arbitrary_comm_bytes() {
            let row = b"42 (a) \xff\n b) S 1 42 42 7 8 9 10 11 12 13 14 15 16 17 18 19 1 21 123 23";
            assert_eq!(
                parse(42, row).unwrap(),
                Task {
                    pid: 42,
                    parent: 1,
                    group: 42,
                    session: 42,
                    start: 123,
                    dead: false,
                    stopped: false,
                }
            );
            assert!(parse(43, row).is_err());
            assert!(parse(42, b"42 (broken) S 1 42 42").is_err());
        }

        #[test]
        fn detached_stat_only_reports_disappearance_after_the_last_thread() {
            for state in ["R", "X"] {
                let row =
                    format!("42 (x) {state} 0 -1 -1 0 -1 4227084 452 0 0 0 0 0 0 0 20 0 0 0 123");
                assert!(vanished(&parse(42, row.as_bytes()).unwrap_err()));
                for invalid in [
                    row.replace("0 -1 -1", "0 42 -1"),
                    row.replace("20 0 0", "20 0 1"),
                ] {
                    assert_eq!(
                        parse(42, invalid.as_bytes()).unwrap_err().kind(),
                        io::ErrorKind::InvalidData
                    );
                }
            }
        }

        #[test]
        fn lost_leader_marker_allows_only_a_fresh_walk() {
            use std::os::unix::process::CommandExt;
            let mut command = std::process::Command::new("sleep");
            command.arg("10").env_remove("PSYCHE_LAUNCH");
            // SAFETY: setsid is async-signal-safe and takes no arguments.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let mut child = command.spawn().unwrap();
            let pid = child.id();
            let start = started(pid).unwrap();
            let worker = super::launch(pid, start, "missing").unwrap();
            let scan = |previous| {
                worker.snapshot(Instant::now() + Duration::from_secs(1), &previous, false)
            };
            let first = scan(HashMap::new());
            let changed = scan(HashMap::from([(pid, start + 1)]));
            let lost = scan(HashMap::from([(pid, start)]));
            let status = child.try_wait().unwrap();
            child.kill().unwrap();
            child.wait().unwrap();
            assert_eq!(status, None);
            assert_eq!(first.unwrap_err().kind(), io::ErrorKind::Other);
            assert_eq!(changed.unwrap_err().kind(), io::ErrorKind::Other);
            assert!(vanished(&lost.unwrap_err()));
        }

        #[test]
        fn zombie_leader_with_threads_is_not_confirmed_gone() {
            for (threads, dead) in [(1, true), (2, false)] {
                let row = format!(
                    "42 (x) Z 1 42 42 7 8 9 10 11 12 13 14 15 16 17 18 19 {threads} 21 123"
                );
                assert_eq!(parse(42, row.as_bytes()).unwrap().dead, dead);
            }
        }

        fn process(pid: u32, parent: u32, session: u32) -> Task {
            Task {
                pid,
                parent,
                group: session,
                session,
                start: 123,
                dead: false,
                stopped: false,
            }
        }

        #[test]
        fn detached_grandchild_and_adopted_orphan_die_before_subreaper() {
            let launch = launch();
            let mut tasks = HashMap::from([
                (42, process(42, 1, 42)),
                (55, process(55, 42, 42)),
                (61, process(61, 55, 61)),
                (62, process(62, 61, 61)),
                (70, process(70, 42, 70)),
                (90, process(90, 1, 90)),
            ]);
            let targets = |tasks: &HashMap<u32, Task>| {
                leaves(42, launch.descendants(tasks).unwrap().into_iter())
            };
            assert_eq!(targets(&tasks), HashSet::from([62, 70]));
            tasks.remove(&55);
            tasks.get_mut(&61).unwrap().parent = 42;
            tasks.get_mut(&62).unwrap().dead = true;
            assert_eq!(targets(&tasks), HashSet::from([61, 70]));
            tasks.remove(&61);
            tasks.remove(&70);
            assert_eq!(targets(&tasks), HashSet::from([42]));
        }

        #[test]
        fn orphan_forest_only_follows_surviving_session_roots() {
            let tasks = HashMap::from([
                (55, process(55, 1, 42)),
                (61, process(61, 55, 61)),
                (70, process(70, 1, 70)),
            ]);
            let tree = launch().descendants(&tasks).unwrap();
            assert_eq!(tree.len(), 2);
            assert_eq!(leaves(42, tree.into_iter()), HashSet::from([61]));
        }

        #[test]
        fn inconsistent_snapshot_cannot_make_leader_a_leaf() {
            let mut tasks = HashMap::from([(42, process(42, 1, 42)), (55, process(55, 54, 42))]);
            assert!(launch().descendants(&tasks).is_err());
            let child = tasks.get_mut(&55).unwrap();
            child.parent = 42;
            child.session = 55;
            child.group = 55;
            child.start = 122;
            assert!(launch().descendants(&tasks).is_err());
        }

        #[test]
        fn reject_reused_leader_and_inconsistent_orphan_membership() {
            let launch = launch();
            let mut task = process(42, 1, 42);
            assert!(launch.member(&task).unwrap());
            task.start += 1;
            assert!(launch.member(&task).is_err());
            task.pid = 57;
            assert!(launch.member(&task).unwrap());
            task.start = 122;
            assert!(launch.member(&task).is_err());
            task.start = 124;
            task.session = 56;
            assert!(launch.member(&task).is_err());
            task.group = 56;
            assert!(!launch.member(&task).unwrap());
        }

        #[test]
        fn nonce_is_a_whole_environment_entry() {
            let launch = launch();
            assert!(launch.marked(b"X=\xff\0PSYCHE_LAUNCH=abc\0Y=z\0"));
            assert!(!launch.marked(b"PSYCHE_LAUNCH=abc"));
            assert!(!launch.marked(b"X=PSYCHE_LAUNCH=abc\0PSYCHE_LAUNCH=abcd\0"));
            assert!(!launch.marked(b""));
        }

        #[test]
        fn invalid_identifiers_fail_before_accessing_procfs() {
            for pid in [0, 1, u32::MAX] {
                assert!(super::super::stop(pid, 123, "abc").is_err());
            }
            for nonce in ["", "abc\0other"] {
                assert!(super::super::inspect(42, 123, nonce).is_err());
            }
        }
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod cleanup_tests {
    use super::*;

    #[test]
    fn a_detached_process_keeps_what_it_started_but_not_its_parent() {
        let rows = [
            (42, 1, false),
            (50, 42, false),
            (52, 51, false),
            (51, 50, true),
            (53, 52, false),
        ];
        let kept = detached(42, &rows);
        assert_eq!(kept, std::collections::HashSet::from([51, 52, 53]));
        assert!(detached(42, &[(42, 1, true), (50, 42, false)]).is_empty());
    }

    #[test]
    fn cleanup_rejects_foreign_pid_before_process_lookup() {
        // Include a valid-looking PID so ordinary range checks cannot suffice.
        let foreign = if std::process::id() == 42 { 43 } else { 42 };
        for pid in [0, foreign, u32::MAX] {
            let error = cleanup(
                pid,
                "abc",
                false,
                #[cfg(target_os = "macos")]
                io::pipe().unwrap().0,
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn survivor_names_exclude_paths_and_line_breaks() {
        assert_eq!(
            basename(std::path::Path::new("/private/a\nb")).unwrap(),
            "a?b"
        );
        assert!(survivors(0, 1, "test").is_err());
    }
}
