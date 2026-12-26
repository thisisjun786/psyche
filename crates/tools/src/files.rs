//! The worker starts in the session root. Resolve one name per descriptor,
//! including the leaf. No check authorizes following a subsequent symlink.
//! As in the runtime's xfs Unix walker and builtins atomic writer, keep
//! directories open and publish complete files by sibling rename.
//!
//! Linux requires openat2 (5.6+). On macOS the host must isolate mounts.
//! Both require preventing moves of open directories outside the root.
//! Rename is atomic, but is not compare-and-swap against concurrent
//! writers. The host serializes mutations. Replacement preserves rwx bits,
//! not ownership, ACLs or xattrs. A killed writer can leave a staging file.

use psyche_tools::output::MAX_BYTES;
use std::collections::BTreeSet;
use std::ffi::{CStr, CString};
use std::fs::{File, Permissions};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(120);

#[derive(Clone, Copy)]
struct Deadline(Instant);

impl Deadline {
    fn new() -> Self {
        Self(Instant::now() + LIMIT)
    }

    fn check(self) -> io::Result<()> {
        let now = Instant::now();
        #[cfg(test)]
        let now = now + Duration::from_secs(changes::ELAPSED.get());
        if now >= self.0 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "120 s time limit reached",
            ));
        }
        Ok(())
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn result<T>(path: &str, action: impl FnOnce(Deadline) -> io::Result<T>) -> Result<T, String> {
    if path.len() >= libc::PATH_MAX as usize {
        return Err("path exceeds the system path limit".into());
    }
    action(Deadline::new()).map_err(|error| format!("{path}: {error}"))
}

fn too_large() -> io::Error {
    invalid(&format!("file exceeds the {MAX_BYTES}-byte limit"))
}

fn notice() -> String {
    format!("[Partial output: {MAX_BYTES}-byte limit reached]")
}

// Keep the actual cut at the end for the journal's partial-value matcher.
fn prepend_notice(text: &mut String, mut header: String) -> bool {
    if !text.is_empty() {
        header.push('\n');
    }
    let clipped = text.len() > MAX_BYTES - header.len();
    text.truncate(text.floor_char_boundary(MAX_BYTES - header.len()));
    text.insert_str(0, &header);
    clipped
}

// Stop before growing the allocation past the cap, even for a single
// unterminated line. Probe EOF separately so an exact fit stays complete.
fn prefix(
    reader: &mut impl BufRead,
    mut lines: usize,
    deadline: Deadline,
) -> io::Result<(String, bool)> {
    let mut bytes = Vec::new();
    while bytes.len() < MAX_BYTES && lines > 0 {
        deadline.check()?;
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        let mut take = chunk.len().min(MAX_BYTES - bytes.len());
        for (i, &byte) in chunk[..take].iter().enumerate() {
            if byte == b'\n' {
                lines -= 1;
                if lines == 0 {
                    take = i + 1;
                    break;
                }
            }
        }
        bytes.extend_from_slice(&chunk[..take]);
        reader.consume(take);
    }
    let more = !reader.fill_buf()?.is_empty();
    deadline.check()?;
    if more
        && bytes.len() == MAX_BYTES
        && let Err(error) = std::str::from_utf8(&bytes)
        && error.error_len().is_none()
    {
        bytes.truncate(error.valid_up_to());
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "expected UTF-8 file contents"))?;
    Ok((text, more))
}

fn components(path: &str) -> io::Result<Vec<CString>> {
    if path.is_empty() || path.starts_with('/') || path.as_bytes().contains(&0) {
        return Err(invalid("expected a nonempty relative path without NUL"));
    }
    path.split('/')
        .filter(|part| !matches!(*part, "" | "."))
        .map(|part| {
            if part == ".." {
                return Err(invalid("parent traversal is forbidden"));
            }
            CString::new(part).map_err(|_| invalid("invalid name"))
        })
        .collect()
}

fn open(dir: &File, name: &CStr, flags: i32) -> io::Result<File> {
    #[cfg(test)]
    if flags & libc::O_DIRECTORY == 0 {
        changes::before_open();
    }
    let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOCTTY;
    #[cfg(target_os = "linux")]
    let fd = {
        // SAFETY: all fields of open_how are unsigned integers.
        let mut how: libc::open_how = unsafe { std::mem::zeroed() };
        how.flags = flags as u64;
        how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV;
        if flags & libc::O_CREAT != 0 {
            how.mode = 0o600;
        }
        // SAFETY: all input storage lives across the call, with the size
        // of the exact kernel structure passed as the last argument.
        unsafe {
            libc::syscall(
                libc::SYS_openat2,
                dir.as_raw_fd(),
                name.as_ptr(),
                &how,
                std::mem::size_of_val(&how),
            ) as i32
        }
    };
    // SAFETY: the directory and C string live across openat. The variadic
    // mode is promoted to int even on platforms with a 16-bit mode_t.
    #[cfg(target_os = "macos")]
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, 0o600_i32) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat transferred a new descriptor to us.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn directory(parts: &[CString], create: bool) -> io::Result<File> {
    let mut dir = File::open(".")?;
    for part in parts {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY;
        dir = match open(&dir, part, flags) {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                // SAFETY: part is a single name beneath a live directory.
                if unsafe { libc::mkdirat(dir.as_raw_fd(), part.as_ptr(), 0o700) } < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::AlreadyExists {
                        return Err(error);
                    }
                }
                open(&dir, part, flags)?
            }
            other => other?,
        };
    }
    Ok(dir)
}

fn parent(path: &str, create: bool) -> io::Result<(File, CString)> {
    let mut parts = components(path)?;
    if path.ends_with('/') || path.ends_with("/.") {
        return Err(invalid("expected a file name"));
    }
    let name = parts.pop().ok_or_else(|| invalid("expected a file name"))?;
    Ok((directory(&parts, create)?, name))
}

fn stat(dir: &File, name: &CStr) -> io::Result<libc::stat> {
    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: fstatat initializes info on success, without resolving links.
    let rc = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            info.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatat succeeded.
    Ok(unsafe { info.assume_init() })
}

fn regular(info: &libc::stat) -> bool {
    info.st_mode & libc::S_IFMT == libc::S_IFREG && info.st_nlink == 1
}

fn same_file(before: &libc::stat, now: &libc::stat) -> io::Result<()> {
    if !regular(before)
        || !regular(now)
        || before.st_dev != now.st_dev
        || before.st_ino != now.st_ino
    {
        return Err(invalid("file changed or is not a single-link regular file"));
    }
    Ok(())
}

fn unchanged(before: &libc::stat, now: &libc::stat) -> io::Result<()> {
    same_file(before, now)?;
    if before.st_size != now.st_size
        || before.st_mtime != now.st_mtime
        || before.st_mtime_nsec != now.st_mtime_nsec
        || before.st_ctime != now.st_ctime
        || before.st_ctime_nsec != now.st_ctime_nsec
    {
        return Err(invalid(
            "file changed since it was opened. Read it again before retrying",
        ));
    }
    Ok(())
}

fn descriptor_stat(file: &File) -> io::Result<libc::stat> {
    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: fstat initializes info on success for this live descriptor.
    if unsafe { libc::fstat(file.as_raw_fd(), info.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstat succeeded.
    Ok(unsafe { info.assume_init() })
}

struct Original {
    file: File,
    before: libc::stat,
}

fn open_regular(dir: &File, name: &CStr, access: i32) -> io::Result<Original> {
    let info = stat(dir, name)?;
    if !regular(&info) {
        return Err(invalid("expected a single-link regular file"));
    }
    let file = open(dir, name, access)?;
    let opened = descriptor_stat(&file)?;
    if access == libc::O_RDONLY {
        same_file(&info, &opened)?;
    } else {
        unchanged(&info, &opened)?;
    }
    Ok(Original { file, before: info })
}

fn load(dir: &File, name: &CStr) -> io::Result<Original> {
    // A writable directory alone would let rename bypass the file's ACL.
    // Open without truncating so the kernel checks the caller's access.
    open_regular(dir, name, libc::O_RDWR)
}

pub(crate) struct Capture {
    pub text: String,
    pub cut: Option<usize>,
}

impl Capture {
    fn new(text: String, limited: bool) -> Self {
        Self {
            cut: limited.then_some(text.len()),
            text,
        }
    }
}

pub(crate) fn read_output(path: &str, offset: usize, limit: usize) -> Result<Capture, String> {
    result(path, |deadline| {
        if offset == 0 || limit == 0 {
            return Err(invalid("offset and limit must be positive"));
        }
        let (dir, name) = parent(path, false)?;
        let mut reader = BufReader::new(open_regular(&dir, &name, libc::O_RDONLY)?.file);
        // A single skipped line may itself be arbitrarily large.
        let mut remaining = offset - 1;
        while remaining > 0 {
            deadline.check()?;
            let bytes = reader.fill_buf()?;
            if bytes.is_empty() {
                return Err(invalid("offset is past the end of the file"));
            }
            let mut consumed = bytes.len();
            for (i, &byte) in bytes.iter().enumerate() {
                if byte == b'\n' {
                    remaining -= 1;
                    if remaining == 0 {
                        consumed = i + 1;
                        break;
                    }
                }
            }
            reader.consume(consumed);
        }
        let (mut page, more) = prefix(&mut reader, limit, deadline)?;
        if page.is_empty() && offset > 1 {
            return Err(invalid("offset is past the end of the file"));
        }
        if more {
            let next = format!("[next offset: {}]", offset.saturating_add(limit));
            if page.len() + next.len() <= MAX_BYTES {
                page.push_str(&next);
            } else {
                let warning = notice();
                let skipped = " [remainder of line omitted]";
                let reserve = warning.len()
                    + skipped.len()
                    + format!("[next offset: {}]\n", usize::MAX).len();
                page.truncate(page.floor_char_boundary(MAX_BYTES - reserve));
                let complete = page.bytes().filter(|&b| b == b'\n').count();
                let skipped = if complete == 0 { skipped } else { "" };
                let next = offset.saturating_add(complete.max(1));
                prepend_notice(
                    &mut page,
                    format!("{warning}{skipped}[next offset: {next}]"),
                );
                return Ok(Capture::new(page, true));
            }
        }
        Ok(Capture::new(page, false))
    })
}

fn replace(
    dir: &File,
    name: &CStr,
    original: Option<&Original>,
    text: &str,
    deadline: Deadline,
) -> io::Result<()> {
    deadline.check()?;
    let nonce = RandomState::new().hash_one(name);
    let temp = CString::new(format!(".psyche-{nonce:016x}")).unwrap();
    if temp.as_c_str() == name {
        return Err(invalid("staging name collision"));
    }
    let mut file = open(dir, &temp, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY)?;
    let mut update = || {
        for chunk in text.as_bytes().chunks(64 * 1024) {
            deadline.check()?;
            file.write_all(chunk)?;
        }
        if let Some(old) = original {
            file.set_permissions(Permissions::from_mode(old.file.metadata()?.mode() & 0o777))?;
        }
        file.sync_all()?;
        #[cfg(test)]
        changes::after_staging();
        unchanged(&descriptor_stat(&file)?, &stat(dir, &temp)?)?;
        deadline.check()?;
        let fd = dir.as_raw_fd();
        let rc = if let Some(old) = original {
            // A fresh fstat of the original descriptor would also see an
            // in-place save. Compare the name to the pre-read snapshot.
            unchanged(&old.before, &stat(dir, name)?)?;
            deadline.check()?;
            // SAFETY: both names are live, single components on the same fd.
            unsafe { libc::renameat(fd, temp.as_ptr(), fd, name.as_ptr()) }
        } else {
            // SAFETY: same as renameat. Refuse a concurrently created target.
            #[cfg(target_os = "linux")]
            unsafe {
                libc::syscall(
                    libc::SYS_renameat2,
                    fd,
                    temp.as_ptr(),
                    fd,
                    name.as_ptr(),
                    libc::RENAME_NOREPLACE,
                ) as i32
            }
            #[cfg(target_os = "macos")]
            unsafe {
                libc::renameatx_np(fd, temp.as_ptr(), fd, name.as_ptr(), libc::RENAME_EXCL)
            }
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    let outcome = update();
    if outcome.is_err() {
        // SAFETY: unlinkat removes only the staging name, never its referent.
        unsafe { libc::unlinkat(dir.as_raw_fd(), temp.as_ptr(), 0) };
    }
    outcome
}

pub(crate) fn write(path: &str, content: &str) -> Result<String, String> {
    result(path, |deadline| {
        if content.len() > MAX_BYTES {
            return Err(too_large());
        }
        let (dir, name) = parent(path, true)?;
        let original = match open_regular(&dir, &name, libc::O_WRONLY) {
            Ok(file) => Some(file),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        replace(&dir, &name, original.as_ref(), content, deadline)?;
        Ok(format!("Wrote {} bytes to {path}", content.len()))
    })
}

// Index an eight-byte prefix of each long match. A matching window only
// selects candidates; check every byte before accepting a position. Scan
// overlapping windows so a repeated match cannot hide behind the first.
fn locate_long(
    original: &str,
    ranges: &mut [(usize, &str, &str)],
    deadline: Deadline,
) -> io::Result<()> {
    if ranges.len() <= 32 || ranges[0].1.len() < 8 {
        for (position, old, _) in ranges {
            deadline.check()?;
            #[cfg(test)]
            matcher::scan();
            let start = original.find(*old).ok_or_else(|| invalid("no match"))?;
            let next = start + old.chars().next().unwrap().len_utf8();
            if original[next..].contains(*old) {
                return Err(invalid("match is not unique"));
            }
            *position = start;
        }
        return Ok(());
    }

    let mut prefixes = std::collections::HashMap::new();
    for (index, &(_, old, _)) in ranges.iter().enumerate() {
        prefixes
            .entry(&old.as_bytes()[..8])
            .or_insert_with(Vec::new)
            .push(index);
    }
    let mut repeated = vec![false; ranges.len()];
    let mut budget = 32 * MAX_BYTES;
    #[cfg(test)]
    matcher::scan();
    for (at, window) in original.as_bytes().windows(8).enumerate() {
        if at % 4096 == 0 {
            deadline.check()?;
        }
        let Some(indices) = prefixes.get(window) else {
            continue;
        };
        for &index in indices {
            let (position, old, _) = &mut ranges[index];
            budget = budget.checked_sub(old.len()).ok_or_else(|| {
                invalid("too many matching edit prefixes. Split the edits into smaller batches")
            })?;
            if original.as_bytes()[at..].starts_with(old.as_bytes()) {
                if *position == usize::MAX {
                    *position = at;
                } else {
                    repeated[index] = true;
                }
            }
        }
    }
    // Report missing and repeated patterns in the original validation order.
    for ((position, _, _), duplicate) in ranges.iter().zip(repeated) {
        if *position == usize::MAX {
            return Err(invalid("no match"));
        }
        if duplicate {
            return Err(invalid("match is not unique"));
        }
    }
    Ok(())
}

// For large batches, avoid scanning the whole file once per short pattern.
// A valid batch is prefix-free: matching both a word and its prefix would
// violate uniqueness or overlap. Thus one binary search per character finds
// every short match. At most sqrt(n) longer patterns can fit in n bytes.
fn locate(
    original: &str,
    ranges: &mut [(usize, &str, &str)],
    deadline: Deadline,
) -> io::Result<()> {
    let threshold = original.len().isqrt();
    ranges.sort_unstable_by_key(|&(_, old, _)| old.len());
    let split = if ranges.len() <= 32 {
        0
    } else {
        ranges.partition_point(|&(_, old, _)| old.len() <= threshold)
    };
    let (short, long) = ranges.split_at_mut(split);
    locate_long(original, long, deadline)?;
    if !short.is_empty() {
        short.sort_unstable_by(|a, b| a.1.cmp(b.1));
        if short
            .windows(2)
            .any(|pair| pair[1].1.starts_with(pair[0].1))
        {
            return Err(invalid("edits overlap or match is not unique"));
        }
        for (i, (start, _)) in original.char_indices().enumerate() {
            if i % 1024 == 0 {
                deadline.check()?;
            }
            let suffix = &original[start..];
            let index = short.partition_point(|&(_, old, _)| old <= suffix);
            if index != 0 && suffix.starts_with(short[index - 1].1) {
                let position = &mut short[index - 1].0;
                if *position != usize::MAX {
                    return Err(invalid("match is not unique"));
                }
                *position = start;
            }
        }
        if short.iter().any(|range| range.0 == usize::MAX) {
            return Err(invalid("no match"));
        }
    }
    Ok(())
}

pub(crate) fn edit(path: &str, edits: &[(&str, &str)]) -> Result<String, String> {
    result(path, |deadline| {
        if edits.is_empty() {
            return Err(invalid("provide at least one edit"));
        }
        let (dir, name) = parent(path, false)?;
        let source = load(&dir, &name)?;
        if source.before.st_size > MAX_BYTES as i64 {
            return Err(too_large());
        }
        let (original, more) = prefix(&mut BufReader::new(&source.file), usize::MAX, deadline)?;
        if more || edits.len() > MAX_BYTES / size_of::<(usize, &str, &str)>() {
            return Err(too_large());
        }
        let mut ranges = Vec::with_capacity(edits.len());
        let mut removed = 0;
        let mut inserted = 0;
        for &(old, new) in edits {
            if old.is_empty() {
                return Err(invalid("empty match"));
            }
            if old.len() > original.len() - removed || new.len() > MAX_BYTES - inserted {
                return Err(invalid("edits exceed the original size or file byte limit"));
            }
            removed += old.len();
            inserted += new.len();
            ranges.push((usize::MAX, old, new));
        }
        let size = original.len() - removed + inserted;
        if size > MAX_BYTES {
            return Err(too_large());
        }
        locate(&original, &mut ranges, deadline)?;
        ranges.sort_unstable_by_key(|range| range.0);
        let mut output = String::with_capacity(size);
        let mut cursor = 0;
        for (start, old, new) in ranges {
            if start < cursor {
                return Err(invalid("edits overlap"));
            }
            output.push_str(&original[cursor..start]);
            output.push_str(new);
            cursor = start + old.len();
        }
        output.push_str(&original[cursor..]);
        replace(&dir, &name, Some(&source), &output, deadline)?;
        Ok(format!("Applied {} edits to {path}", edits.len()))
    })
}

fn entries(
    dir: &File,
    deadline: Deadline,
    mut visit: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    struct Stream(*mut libc::DIR);
    impl Drop for Stream {
        fn drop(&mut self) {
            // SAFETY: this stream uniquely owns a successful fdopendir.
            unsafe { libc::closedir(self.0) };
        }
    }

    let fd = dir.try_clone()?.into_raw_fd();
    // SAFETY: fdopendir consumes this owned descriptor on success.
    let raw = unsafe { libc::fdopendir(fd) };
    if raw.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: ownership stayed with us on error.
        unsafe { libc::close(fd) };
        return Err(error);
    }
    let stream = Stream(raw);
    loop {
        deadline.check()?;
        // SAFETY: clear thread-local errno to distinguish EOF from an error.
        // Only this thread accesses the stream or its current directory entry.
        let entry = unsafe {
            #[cfg(target_os = "linux")]
            libc::__errno_location().write(0);
            #[cfg(target_os = "macos")]
            libc::__error().write(0);
            libc::readdir(stream.0)
        };
        if entry.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(0) {
                return Err(error);
            }
            break;
        }
        // SAFETY: d_name is terminated and valid until the next readdir.
        let name = unsafe { CStr::from_ptr(std::ptr::addr_of!((*entry).d_name).cast()) };
        let name = name.to_str().map_err(|_| invalid("non-UTF-8 file name"))?;
        if !matches!(name, "." | "..") {
            visit(name)?;
        }
    }
    Ok(())
}

// A sorted work queue keeps only the earliest paths that fit. Remember the
// first discarded path so filesystem enumeration order cannot affect the
// retained prefix. Charge space for tree nodes as well as the name bytes.
struct Pending {
    paths: BTreeSet<Box<str>>,
    left: usize,
    cutoff: Option<Box<str>>,
}

impl Pending {
    fn new() -> Self {
        Self {
            paths: BTreeSet::new(),
            left: MAX_BYTES - libc::PATH_MAX as usize,
            cutoff: None,
        }
    }

    fn cost(name: &str) -> usize {
        name.len() + 4 * size_of::<Box<str>>()
    }

    fn push(&mut self, name: &str) {
        if self.cutoff.as_deref().is_some_and(|cut| name >= cut) {
            return;
        }
        if name.len() >= libc::PATH_MAX as usize {
            // No later path can be part of a complete sorted prefix.
            while self.paths.last().is_some_and(|p| p.as_ref() >= name) {
                self.left += Self::cost(&self.paths.pop_last().unwrap());
            }
            self.cutoff = Some(name.into());
            return;
        }
        let cost = Self::cost(name);
        if !self.paths.insert(name.into()) {
            return;
        }
        while self.left < cost {
            let last = self.paths.pop_last().unwrap();
            self.left += Self::cost(&last);
            self.cutoff = Some(last);
        }
        self.left -= cost;
    }

    fn pop(&mut self) -> Option<Box<str>> {
        let first = self.paths.pop_first()?;
        self.left += Self::cost(&first);
        Some(first)
    }
}

#[derive(Default)]
struct Output {
    text: String,
    partial: bool,
    timed_out: bool,
    skipped: usize,
}

impl Output {
    fn row(&mut self, parts: &[&str]) -> bool {
        let separator = if self.text.is_empty() { "" } else { "\n" };
        for part in std::iter::once(separator).chain(parts.iter().copied()) {
            let take = part.floor_char_boundary((MAX_BYTES - self.text.len()).min(part.len()));
            if self.text.len() + take > self.text.capacity() && self.text.capacity() > MAX_BYTES / 2
            {
                self.text.reserve_exact(MAX_BYTES - self.text.len());
            }
            self.text.push_str(&part[..take]);
            if take < part.len() {
                self.partial = true;
                return false;
            }
        }
        #[cfg(test)]
        changes::after_row();
        true
    }

    fn finish(mut self, pending: Pending) -> Capture {
        let path_limit = pending
            .cutoff
            .as_deref()
            .is_some_and(|p| p.len() >= libc::PATH_MAX as usize);
        let mut limited = self.partial || (!path_limit && pending.cutoff.is_some());
        let mut header = if path_limit {
            "[Partial output: path length limit reached]".to_owned()
        } else if limited {
            notice()
        } else {
            String::new()
        };
        if self.timed_out {
            if !header.is_empty() {
                header.push('\n');
            }
            header.push_str("[Partial output: 120 s time limit reached]");
        }
        if self.skipped > 0 {
            let plural = if self.skipped == 1 { "" } else { "s" };
            let skipped = format!("[Skipped {} unreadable path{plural}]", self.skipped);
            if header.is_empty() {
                if self.text.len() + skipped.len() < MAX_BYTES {
                    self.row(&[&skipped]);
                    return Capture::new(self.text, false);
                }
                limited = true;
                header = notice();
            }
            header.push('\n');
            header.push_str(&skipped);
        }
        if !header.is_empty() {
            limited |= prepend_notice(&mut self.text, header);
        }
        Capture::new(self.text, limited)
    }
}

pub(crate) fn list_output(path: &str) -> Result<Capture, String> {
    result(path, |deadline| {
        let dir = directory(&components(path)?, false)?;
        let mut pending = Pending::new();
        entries(&dir, deadline, |name| {
            pending.push(name);
            Ok(())
        })?;
        let mut output = Output::default();
        while let Some(name) = pending.pop() {
            deadline.check()?;
            let component = CString::new(name.as_bytes()).unwrap();
            let is_dir = stat(&dir, &component)?.st_mode & libc::S_IFMT == libc::S_IFDIR;
            if !output.row(&[&name, if is_dir { "/" } else { "" }]) {
                break;
            }
        }
        Ok(output.finish(pending))
    })
}

/// Search session-relative paths or UTF-8 lines. Skip links, special files
/// and non-UTF-8 content during a walk. Explicit unsafe targets fail closed.
pub(crate) fn search_output(path: &str, query: &str, names: bool) -> Result<Capture, String> {
    result(path, |deadline| {
        if query.is_empty() {
            return Err(invalid("provide a nonempty search string"));
        }
        let parts = components(path)?;
        let start = parts
            .iter()
            .map(|part| part.to_str().unwrap())
            .collect::<Vec<_>>()
            .join("/");
        let mut pending = Pending::new();
        pending.push(&start);
        let mut output = Output::default();
        while let Some(base) = pending.pop() {
            match search_path(&base, query, names, &mut pending, &mut output, deadline) {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => output.skipped += 1,
                Err(e) if e.kind() == io::ErrorKind::TimedOut && deadline.check().is_err() => {
                    output.timed_out = true;
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(output.finish(pending))
    })
}

// Return false only when the output buffer cannot accept another row.
fn search_path(
    base: &str,
    query: &str,
    names: bool,
    pending: &mut Pending,
    output: &mut Output,
    deadline: Deadline,
) -> io::Result<bool> {
    deadline.check()?;
    let dir = if base.is_empty() {
        File::open(".")?
    } else {
        let (parent, name) = parent(base.trim_end_matches('/'), false)?;
        let info = stat(&parent, &name)?;
        deadline.check()?;
        if regular(&info) {
            if names {
                return Ok(!base.contains(query) || output.row(&[base]));
            }
            let file = open(&parent, &name, libc::O_RDONLY)?;
            same_file(&info, &descriptor_stat(&file)?)?;
            let (text, more) = match prefix(&mut BufReader::new(file), usize::MAX, deadline) {
                Ok(page) => page,
                Err(e) if e.kind() == io::ErrorKind::InvalidData => return Ok(true),
                Err(e) => return Err(e),
            };
            output.partial |= more;
            let mut lines = text.lines().enumerate().peekable();
            while let Some((index, line)) = lines.next() {
                deadline.check()?;
                if !line.contains(query) {
                    continue;
                }
                if !output.row(&[base, ":", &(index + 1).to_string(), ":", line]) {
                    return Ok(false);
                }
                // A clipped match must never become an interior fragment.
                if more && !text.ends_with('\n') && lines.peek().is_none() {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        open(&parent, &name, libc::O_DIRECTORY | libc::O_RDONLY)?
    };
    let separator = if base.is_empty() || base.ends_with('/') {
        ""
    } else {
        "/"
    };
    entries(&dir, deadline, |child| {
        let info = match stat(&dir, &CString::new(child).unwrap()) {
            Ok(info) => info,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                output.skipped += 1;
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        if info.st_mode & libc::S_IFMT == libc::S_IFDIR {
            pending.push(&format!("{base}{separator}{child}/"));
        } else if regular(&info) {
            pending.push(&format!("{base}{separator}{child}"));
        }
        Ok(())
    })?;
    Ok(true)
}

#[cfg(test)]
fn read(path: &str, offset: usize, limit: usize) -> Result<String, String> {
    read_output(path, offset, limit).map(|output| output.text)
}

#[cfg(test)]
fn search(path: &str, query: &str, names: bool) -> Result<String, String> {
    search_output(path, query, names).map(|output| output.text)
}

#[cfg(test)]
fn ls(path: &str) -> Result<String, String> {
    list_output(path).map(|output| output.text)
}

#[cfg(test)]
#[path = "../tests/files/matcher.rs"]
mod matcher;

#[cfg(test)]
#[path = "../tests/files/changes.rs"]
mod changes;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    // Keep cwd unchanged so these cases can run in parallel.
    pub(super) struct Tree(String);

    impl Tree {
        pub(super) fn new() -> Self {
            let name = format!(".files-test-{:016x}", RandomState::new().hash_one(()));
            fs::create_dir(&name).unwrap();
            Self(name)
        }

        pub(super) fn path(&self, name: &str) -> String {
            format!("{}/{name}", self.0)
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn writes_parents_and_pages_without_changing_line_endings() {
        let tree = Tree::new();
        let path = tree.path("one/two/file");
        write(&path, "a\r\n\nlast").unwrap();
        assert_eq!(read(&path, 1, 2).unwrap(), "a\r\n\n[next offset: 3]");
        assert_eq!(read(&path, 3, usize::MAX).unwrap(), "last");
        assert!(read(&path, 0, 1).is_err());
        assert!(read(&path, 1, 0).is_err());
        assert!(read(&path, 4, 1).is_err());
        let before = File::open(&path).unwrap();
        write(&path, "").unwrap();
        assert_eq!(read(&path, 1, 1).unwrap(), "");
        assert_eq!(io::read_to_string(before).unwrap(), "a\r\n\nlast");
    }

    #[test]
    fn all_edits_use_original_ranges_or_none_are_published() {
        let tree = Tree::new();
        let path = tree.path("file");
        let original = "één aaa two";
        write(&path, original).unwrap();
        for edits in [
            vec![],
            vec![("", "x")],
            vec![("één", "x"), ("absent", "y")],
            vec![("aa", "x")],
            vec![("één a", "x"), ("aaa", "y")],
            vec![("two", "x"), ("two", "y")],
        ] {
            assert!(edit(&path, &edits).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
        }
        edit(&path, &[("two", "één"), ("één", "two"), (" aaa", "")]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "two één");
        assert_eq!(ls(&tree.0).unwrap(), "file");
    }

    #[test]
    fn rejects_unsafe_components_before_creating_any_parent() {
        let tree = Tree::new();
        for path in ["", ".", "/absolute", "bad\0name", "../other", "dir/.."] {
            assert!(parent(path, false).is_err());
        }
        assert!(write(&tree.path("new/../other"), "bad").is_err());
        assert_eq!(ls(&tree.0).unwrap(), "");
        assert!(components(".").unwrap().is_empty());
        assert!(search(&tree.0, "", false).is_err());
    }

    #[test]
    fn rejects_leaf_and_parent_links_and_special_files() {
        let tree = Tree::new();
        let other = Tree::new();
        let target = other.path("file");
        fs::write(&target, "untouched").unwrap();
        symlink(format!("../{target}"), tree.path("link")).unwrap();
        symlink(format!("../{}", other.0), tree.path("dir")).unwrap();
        fs::hard_link(&target, tree.path("hard")).unwrap();
        let fifo = CString::new(tree.path("fifo")).unwrap();
        // SAFETY: the path is a live C string within the test directory.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        for leaf in ["link", "dir/file", "hard", "fifo"] {
            let path = tree.path(leaf);
            assert!(read(&path, 1, 1).is_err());
            assert!(write(&path, "bad").is_err());
            assert!(edit(&path, &[("untouched", "bad")]).is_err());
            assert!(search(&path, "untouched", false).is_err());
        }
        assert!(ls(&tree.path("dir")).is_err());
        assert!(write(&tree.path("dir/new/file"), "bad").is_err());
        assert_eq!(ls(&other.0).unwrap(), "file");
        assert_eq!(search(&tree.0, "untouched", false).unwrap(), "");
        assert_eq!(fs::read_to_string(target).unwrap(), "untouched");
    }

    #[test]
    fn swapped_parent_cannot_redirect_an_open_directory() {
        let tree = Tree::new();
        let other = Tree::new();
        let path = tree.path("sub/file");
        write(&path, "inside").unwrap();
        let (dir, name) = parent(&path, false).unwrap();
        let old = load(&dir, &name).unwrap();
        fs::rename(tree.path("sub"), tree.path("moved")).unwrap();
        symlink(format!("../{}", other.0), tree.path("sub")).unwrap();
        replace(&dir, &name, Some(&old), "changed", Deadline::new()).unwrap();
        assert_eq!(ls(&other.0).unwrap(), "");
        assert_eq!(read(&tree.path("moved/file"), 1, 1).unwrap(), "changed");
    }

    #[test]
    fn lists_one_level_and_searches_literal_text_in_path_order() {
        let tree = Tree::new();
        let a = tree.path("a.txt");
        let z = tree.path("z/file.txt");
        write(&z, ".*").unwrap();
        write(&a, "ignore\n.*\n.* too").unwrap();
        fs::write(tree.path("binary"), [0xff]).unwrap();
        assert_eq!(ls(&tree.0).unwrap(), "a.txt\nbinary\nz/");
        assert_eq!(search(&tree.0, ".txt", true).unwrap(), format!("{a}\n{z}"));
        assert_eq!(
            search(&tree.0, ".*", false).unwrap(),
            format!("{a}:2:.*\n{a}:3:.* too\n{z}:1:.*")
        );
        assert_eq!(search(&z, ".*", false).unwrap(), format!("{z}:1:.*"));
    }

    #[test]
    fn huge_line_keeps_a_valid_prefix_and_reports_both_limits() {
        let tree = Tree::new();
        let file = tree.path("text");
        let mut text = String::from("first\nhit ");
        text.push_str(&"x".repeat(MAX_BYTES - text.len() - 1));
        text.push_str("🍊\nlast");
        fs::write(&file, text).unwrap();
        let page = read(&file, 1, usize::MAX).unwrap();
        assert!(page.starts_with(&format!("{}[next offset: 2]\nfirst\nhit ", notice())));
        assert!(page.len() <= MAX_BYTES);
        assert!(page.contains(&notice()));
        assert!(page.ends_with('x'));
        let giant = read(&file, 2, 1).unwrap();
        assert!(giant.starts_with(&format!(
            "{} [remainder of line omitted][next offset: 3]\nhit ",
            notice()
        )));
        assert_eq!(read(&file, 3, 1).unwrap(), "last");
        let hits = search(&file, "hit", false).unwrap();
        assert!(hits.starts_with(&format!("{}\n{file}:2:hit ", notice())));
        assert!(hits.len() <= MAX_BYTES);
        assert!(hits.ends_with('x'));
        assert_eq!(search(&file, "last", false).unwrap(), notice());
    }

    #[test]
    fn exact_fit_is_complete_and_oversized_edits_never_publish() {
        let tree = Tree::new();
        let file = tree.path("file");
        let mut text = "x".repeat(MAX_BYTES - 1);
        text.push('y');
        write(&file, &text).unwrap();
        assert_eq!(read(&file, 1, 1).unwrap().len(), MAX_BYTES);
        assert!(edit(&file, &[("y", "zz")]).is_err());
        assert!(fs::read_to_string(&file).unwrap() == text);
        text.push('z');
        assert!(write(&tree.path("new/file"), &text).is_err());
        assert!(!std::path::Path::new(&tree.path("new")).exists());
        fs::write(&file, &text).unwrap();
        assert!(edit(&file, &[("yz", "")]).is_err());
        assert!(fs::read_to_string(&file).unwrap() == text);
        assert_eq!(ls(&tree.0).unwrap(), "file");
    }

    #[test]
    fn large_batch_finds_short_and_long_original_matches() {
        let tree = Tree::new();
        let file = tree.path("batch");
        let mut words: Vec<_> = (0..64).map(|i| format!("{i:02}é")).collect();
        words.push("long".repeat(12));
        let original = words.concat();
        let edits: Vec<_> = words
            .iter()
            .rev()
            .map(|word| (word.as_str(), "x"))
            .collect();
        write(&file, &format!("{original}00é")).unwrap();
        assert!(edit(&file, &edits).is_err());
        write(&file, &original).unwrap();
        edit(&file, &edits).unwrap();
        assert_eq!(read(&file, 1, 1).unwrap(), "x".repeat(words.len()));
    }

    #[test]
    fn sorted_traversal_keeps_the_same_prefix_in_either_enumeration_order() {
        for order in [["a", "b", "c", "d"], ["d", "c", "b", "a"]] {
            let mut pending = Pending::new();
            pending.left = 2 * Pending::cost("a");
            for name in order {
                pending.push(name);
            }
            let mut output = Output::default();
            while let Some(name) = pending.pop() {
                assert!(output.row(&[&name]));
            }
            let capture = output.finish(pending);
            assert_eq!(capture.cut, Some(capture.text.len()));
            assert_eq!(capture.text, format!("{}\na\nb", notice()));
        }
    }

    #[test]
    fn combined_rows_cannot_exceed_result_limit() {
        let mut output = Output::default();
        let part = "a".repeat(MAX_BYTES / 2);
        assert!(output.row(&[&part]));
        assert!(!output.row(&[&part]));
        let capture = output.finish(Pending::new());
        assert_eq!(capture.cut, Some(capture.text.len()));
        let result = capture.text;
        assert!(result.len() <= MAX_BYTES);
        assert!(result.starts_with(&format!("{}\n{part}", notice())));
        assert!(result.ends_with('a'));
    }
}
