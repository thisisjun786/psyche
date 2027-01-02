//! The worker starts in the session root. Resolve one name per descriptor,
//! including the leaf. No check authorizes following a subsequent symlink.
//! As in the runtime's xfs Unix walker and builtins atomic writer, keep
//! directories open and publish complete files by sibling rename.
//!
//! Linux requires openat2 (5.6+). On macOS the host must isolate mounts.
//! Both require preventing moves of open directories outside the root.
//! Rename is atomic, but is not compare-and-swap against concurrent
//! writers. Nor is naming a new file where the file system cannot rename
//! without replacing, such as ExFAT. The host serializes mutations. Replacement preserves rwx bits,
//! not ownership, ACLs or xattrs. A killed writer can leave a staging file.
//!
//! `Reach::Any` drops the containment rules for a caller that already has the
//! host account's full access. The kernel resolves links, parents and mounts.

use psys_tools::Kept;
use psys_tools::catalog::DEFAULT_LIMIT;
use psys_tools::excerpt;
use psys_tools::media;
use psys_tools::output::MAX_BYTES;
use psys_tools::spotlight;
use regex::Regex;
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::ffi::{CStr, CString};
use std::fs::{File, Permissions};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

/// Enough to tell a file of another kind from a text.
const HEAD: u64 = 8 * 1024;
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

/// Which paths a file tool may name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Reach {
    /// The session directory only, without following links.
    Session,
    /// Any path the host account can open.
    Any,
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

/// The path that a caller named. A shell reads `~` as the home folder, and a
/// model expects the same here. A file with that very name is `./~`.
fn named_path(path: &str) -> Result<Cow<'_, str>, String> {
    in_home(path, || {
        std::env::home_dir().filter(|home| home.is_absolute())
    })
}

fn in_home(
    path: &str,
    home: impl FnOnce() -> Option<std::path::PathBuf>,
) -> Result<Cow<'_, str>, String> {
    let Some(rest) = path
        .strip_prefix('~')
        .filter(|rest| rest.is_empty() || rest.starts_with('/'))
    else {
        return Ok(path.into());
    };
    let home = home().and_then(|home| home.into_os_string().into_string().ok());
    let home = home.ok_or_else(|| {
        format!("{path}: the home folder is unknown. Give the path from / instead")
    })?;
    Ok(format!("{}{rest}", home.trim_end_matches('/')).into())
}

fn too_large() -> io::Error {
    invalid(&format!("file exceeds the {MAX_BYTES}-byte limit"))
}

fn notice() -> String {
    format!("[Partial output: {MAX_BYTES}-byte limit reached]")
}

// Keep what was collected in front of the limit, after the notice.
fn prepend_notice(text: &mut String, mut header: String) {
    if !text.is_empty() {
        header.push('\n');
    }
    text.truncate(text.floor_char_boundary(MAX_BYTES - header.len()));
    text.insert_str(0, &header);
}

// Stop before growing the allocation past the cap, even for a single
// unterminated line. Probe EOF separately so an exact fit stays complete.
fn prefix(
    reader: &mut impl BufRead,
    mut lines: usize,
    most: usize,
    deadline: Deadline,
) -> io::Result<(String, bool)> {
    let mut bytes = Vec::new();
    while bytes.len() < most && lines > 0 {
        deadline.check()?;
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        let mut take = chunk.len().min(most - bytes.len());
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
        && bytes.len() == most
        && let Err(error) = std::str::from_utf8(&bytes)
        && error.error_len().is_none()
    {
        bytes.truncate(error.valid_up_to());
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "expected UTF-8 file contents"))?;
    Ok((text, more))
}

/// A starting directory and the names to open beneath it, one at a time.
struct Route {
    start: &'static str,
    parts: Vec<CString>,
}

fn route(path: &str, reach: Reach) -> io::Result<Route> {
    if path.is_empty() || path.as_bytes().contains(&0) {
        return Err(invalid("expected a nonempty path without NUL"));
    }
    let mut start = ".";
    let mut rest = path;
    let inside;
    if path.starts_with('/') {
        if reach == Reach::Any {
            start = "/";
        } else {
            inside = within(&std::env::current_dir()?, path)?;
            rest = &inside;
        }
    }
    let parts = rest
        .split('/')
        .filter(|part| !matches!(*part, "" | "."))
        .map(|part| {
            if part == ".." && reach == Reach::Session {
                return Err(invalid("parent traversal is forbidden"));
            }
            CString::new(part).map_err(|_| invalid("invalid name"))
        })
        .collect::<io::Result<_>>()?;
    Ok(Route { start, parts })
}

// Compare names only. Resolving an outside path would reveal whether it exists.
fn within(root: &Path, path: &str) -> io::Result<String> {
    Path::new(path)
        .strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .map(str::to_owned)
        .ok_or_else(|| invalid("path is outside the session directory"))
}

fn open(dir: &File, name: &CStr, flags: i32, reach: Reach) -> io::Result<File> {
    create(dir, name, flags, reach, 0o600)
}

fn create(dir: &File, name: &CStr, flags: i32, reach: Reach, mode: u16) -> io::Result<File> {
    #[cfg(test)]
    if flags & libc::O_DIRECTORY == 0 {
        changes::before_open();
    }
    let flags = flags | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOCTTY;
    let fd = match reach {
        // SAFETY: the directory and C string live across openat. The variadic
        // mode is promoted to int even on platforms with a 16-bit mode_t.
        Reach::Any => unsafe {
            libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, i32::from(mode))
        },
        Reach::Session => beneath(dir, name, flags | libc::O_NOFOLLOW, mode),
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat transferred a new descriptor to us.
    let file = unsafe { File::from_raw_fd(fd) };
    KEPT.admit(&file, flags & libc::O_ACCMODE != libc::O_RDONLY)?;
    Ok(file)
}

/// The paths the host keeps out of reach. A file with several names and a
/// folder reached by another mount still have the same device and inode.
struct Guard {
    kept: Kept,
    files: Vec<(u64, u64)>,
    folders: Vec<(u64, u64)>,
    links: OnceLock<BTreeSet<(u64, u64)>>,
}

static KEPT: LazyLock<Guard> =
    LazyLock::new(|| Guard::new(Kept::from_args(std::env::args_os().skip(1))));

impl Guard {
    fn new(kept: Kept) -> Self {
        let identity = |path: &Path| path.metadata().ok().map(|info| (info.dev(), info.ino()));
        Self {
            files: kept.files().filter_map(identity).collect(),
            folders: kept.folders().filter_map(identity).collect(),
            links: OnceLock::new(),
            kept,
        }
    }

    /// Only a regular file with multiple directory entries needs this lookup.
    /// Build the index at most once per file tool, without following symlinks.
    fn linked_records(&self) -> io::Result<BTreeSet<(u64, u64)>> {
        let mut linked = BTreeSet::new();
        let mut pending: Vec<_> = self.kept.folders().map(Path::to_owned).collect();
        let mut visited = BTreeSet::new();
        while let Some(path) = pending.pop() {
            let info = match path.symlink_metadata() {
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            let id = (info.dev(), info.ino());
            if info.is_file() && info.nlink() > 1 && self.hidden(&path) {
                linked.insert(id);
            } else if info.is_dir() && visited.insert(id) {
                match std::fs::read_dir(path) {
                    Ok(entries) => {
                        for entry in entries {
                            pending.push(entry?.path());
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(linked)
    }

    // If a private directory is unreadable, accept an ordinary linked file
    // only when we can account for every name in the visible working tree.
    fn all_visible(&self, id: (u64, u64), count: u64) -> io::Result<bool> {
        let mut pending = vec![std::env::current_dir()?];
        let mut visited = BTreeSet::new();
        let mut found = 0;
        while let Some(path) = pending.pop() {
            if self.hidden(&path) {
                continue;
            }
            let Ok(info) = path.symlink_metadata() else {
                continue;
            };
            let identity = (info.dev(), info.ino());
            if info.is_dir() && visited.insert(identity) {
                if let Ok(entries) = std::fs::read_dir(path) {
                    pending.extend(entries.flatten().map(|entry| entry.path()));
                }
            } else if id == identity {
                found += 1;
                if found == count {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn hidden(&self, path: &Path) -> bool {
        // A child may work inside its own disposable slot under the data folder.
        self.kept.folders().any(|folder| {
            path.starts_with(folder)
                && !self
                    .kept
                    .free()
                    .is_some_and(|own| own.starts_with(folder) && path.starts_with(own))
        })
    }

    fn denied() -> io::Error {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Psyche keeps its own programs and records out of reach of its tools",
        )
    }

    /// Check the destination before creating a directory or publishing a new file.
    fn creating(&self, dir: &File, name: &CStr) -> io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        if self.kept.is_empty() {
            return Ok(());
        }
        let path =
            psys_tools::open_location(dir)?.join(std::ffi::OsStr::from_bytes(name.to_bytes()));
        if self.kept.files().any(|p| path == p) || self.hidden(&path) {
            return Err(Self::denied());
        }
        Ok(())
    }

    /// Check what was opened rather than its name, so a link, a parent
    /// component or a different spelling makes no difference.
    fn admit(&self, file: &File, change: bool) -> io::Result<()> {
        if self.kept.is_empty() {
            return Ok(());
        }
        let info = file.metadata()?;
        let identity = (info.dev(), info.ino());
        let inside = || {
            let place = psys_tools::open_location(file)?;
            Ok::<_, io::Error>(self.hidden(&place))
        };
        if (change && self.files.contains(&identity))
            || self.folders.contains(&identity)
            || inside()?
        {
            return Err(Self::denied());
        }
        if info.is_file() && info.nlink() > 1 {
            if self.links.get().is_none() {
                match self.linked_records() {
                    Ok(links) => {
                        let _ = self.links.set(links);
                    }
                    Err(error)
                        if error.kind() == io::ErrorKind::PermissionDenied
                            && self.all_visible(identity, info.nlink())? =>
                    {
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                }
            }
            if self
                .links
                .get()
                .is_some_and(|links| links.contains(&identity))
            {
                return Err(Self::denied());
            }
        }
        Ok(())
    }
}

fn beneath(dir: &File, name: &CStr, flags: i32, mode: u16) -> i32 {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: all fields of open_how are unsigned integers.
        let mut how: libc::open_how = unsafe { std::mem::zeroed() };
        how.flags = flags as u64;
        how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV;
        if flags & libc::O_CREAT != 0 {
            how.mode = mode.into();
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
    }
    // SAFETY: as for the openat call above.
    #[cfg(target_os = "macos")]
    unsafe {
        libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, i32::from(mode))
    }
}

fn directory(route: &Route, create: bool, reach: Reach) -> io::Result<File> {
    let mut dir = File::open(route.start)?;
    for part in &route.parts {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY;
        dir = match open(&dir, part, flags, reach) {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                KEPT.creating(&dir, part)?;
                // SAFETY: part is a single name beneath a live directory.
                if unsafe { libc::mkdirat(dir.as_raw_fd(), part.as_ptr(), 0o777) } < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::AlreadyExists {
                        return Err(error);
                    }
                }
                open(&dir, part, flags, reach)?
            }
            other => other?,
        };
    }
    Ok(dir)
}

fn parent(path: &str, create: bool, reach: Reach) -> io::Result<(File, CString)> {
    let mut route = route(path, reach)?;
    if path.ends_with('/') || path.ends_with("/.") {
        return Err(invalid("expected a file name"));
    }
    let name = route
        .parts
        .pop()
        .ok_or_else(|| invalid("expected a file name"))?;
    Ok((directory(&route, create, reach)?, name))
}

// Publishing by rename would replace a link itself. Name its target instead,
// including one that does not exist yet.
fn destination(path: &str, reach: Reach) -> io::Result<Cow<'_, str>> {
    let mut target = Cow::Borrowed(path);
    if reach == Reach::Session {
        return Ok(target);
    }
    for _ in 0..40 {
        let Ok(link) = std::fs::read_link(&*target) else {
            return Ok(target);
        };
        let next = Path::new(&*target)
            .parent()
            .unwrap_or(Path::new("."))
            .join(link);
        target = Cow::Owned(
            next.into_os_string()
                .into_string()
                .map_err(|_| invalid("non-UTF-8 link target"))?,
        );
    }
    Err(invalid("too many symbolic links"))
}

fn stat(dir: &File, name: &CStr) -> io::Result<libc::stat> {
    stat_with(dir, name, libc::AT_SYMLINK_NOFOLLOW)
}

/// Inspect what a caller named, following a link only with full reach.
fn named(dir: &File, name: &CStr, reach: Reach) -> io::Result<libc::stat> {
    match reach {
        Reach::Session => stat(dir, name),
        Reach::Any => stat_with(dir, name, 0),
    }
}

fn stat_with(dir: &File, name: &CStr, flags: i32) -> io::Result<libc::stat> {
    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: fstatat initializes info on success.
    let rc = unsafe { libc::fstatat(dir.as_raw_fd(), name.as_ptr(), info.as_mut_ptr(), flags) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatat succeeded.
    Ok(unsafe { info.assume_init() })
}

fn regular(info: &libc::stat) -> bool {
    info.st_mode & libc::S_IFMT == libc::S_IFREG
}

fn same_file(before: &libc::stat, now: &libc::stat) -> io::Result<()> {
    if !regular(before)
        || !regular(now)
        || before.st_dev != now.st_dev
        || before.st_ino != now.st_ino
    {
        return Err(invalid("file changed or is not a regular file"));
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

fn open_regular(dir: &File, name: &CStr, access: i32, reach: Reach) -> io::Result<Original> {
    let info = named(dir, name, reach)?;
    if !regular(&info) {
        return Err(invalid("expected a regular file"));
    }
    let file = open(dir, name, access, reach)?;
    let opened = descriptor_stat(&file)?;
    if access == libc::O_RDONLY {
        same_file(&info, &opened)?;
    } else {
        unchanged(&info, &opened)?;
    }
    Ok(Original { file, before: info })
}

fn load(dir: &File, name: &CStr, reach: Reach) -> io::Result<Original> {
    // A writable directory alone would let rename bypass the file's ACL.
    // Open without truncating so the kernel checks the caller's access.
    open_regular(dir, name, libc::O_RDWR, reach)
}

/// Whole lines up to the most that a scorer takes at once, and how to go on.
/// Nothing if that much is not all text, or if the ordinary page is longer:
/// a file without scores must still show all of that page.
fn long_page(
    reader: &mut impl BufRead,
    offset: usize,
    limit: Option<usize>,
    deadline: Deadline,
) -> Option<String> {
    let note = |next: usize| format!("[next offset: {next}]");
    let most = excerpt::MOST - note(usize::MAX).len();
    let (mut page, more) = prefix(reader, limit.unwrap_or(usize::MAX), most, deadline).ok()?;
    if more {
        page.truncate(page.rfind('\n')? + 1);
        let lines = page.bytes().filter(|&b| b == b'\n').count();
        if lines < limit.unwrap_or(DEFAULT_LIMIT) {
            return None;
        }
        page.push_str(&note(offset.saturating_add(lines)));
    }
    Some(page).filter(|page| !page.is_empty())
}

/// The contents of a picture, document, recording or film. Nothing for any
/// other file, which is read as text.
pub(crate) fn media_file(path: &str, reach: Reach) -> Result<Option<Vec<u8>>, String> {
    let path = &*named_path(path)?;
    result(path, |deadline| {
        let (dir, name) = parent(path, false, reach)?;
        let Original { mut file, before } = open_regular(&dir, &name, libc::O_RDONLY, reach)?;
        let mut bytes = Vec::new();
        Read::by_ref(&mut file).take(HEAD).read_to_end(&mut bytes)?;
        if !media::recognized(path, &bytes) {
            return Ok(None);
        }
        let most = media::LIMIT;
        let large = || {
            invalid(&format!(
                "the file is larger than the {} MiB that a request can carry",
                most >> 20
            ))
        };
        if u64::try_from(before.st_size).is_ok_and(|size| size > most) {
            return Err(large());
        }
        // One byte more shows that the file has grown.
        let mut rest = file.take(most + 1 - bytes.len() as u64);
        while rest.by_ref().take(1 << 20).read_to_end(&mut bytes)? > 0 {
            deadline.check()?;
        }
        if bytes.len() as u64 > most {
            return Err(large());
        }
        Ok(Some(bytes))
    })
}

/// With `long` and without a limit this reads on to what a scorer takes at once.
pub(crate) fn read_output(
    path: &str,
    offset: usize,
    limit: Option<usize>,
    long: bool,
    reach: Reach,
) -> Result<String, String> {
    let path = &*named_path(path)?;
    let lines = limit;
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    result(path, |deadline| {
        if offset == 0 || limit == 0 {
            return Err(invalid("offset and limit must be positive"));
        }
        let (dir, name) = parent(path, false, reach)?;
        let mut reader = BufReader::new(open_regular(&dir, &name, libc::O_RDONLY, reach)?.file);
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
        if long {
            let start = reader.stream_position()?;
            if let Some(page) = long_page(&mut reader, offset, lines, deadline) {
                return Ok(page);
            }
            reader.seek(SeekFrom::Start(start))?;
        }
        let (mut page, more) = prefix(&mut reader, limit, MAX_BYTES, deadline)?;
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
                return Ok(page);
            }
        }
        Ok(page)
    })
}

/// Give a staged file its name, but never take the place of another file.
fn rename_new(dir: &File, temp: &CStr, name: &CStr) -> io::Result<()> {
    #[cfg(test)]
    if let Some(code) = changes::REFUSED.get() {
        return Err(io::Error::from_raw_os_error(code));
    }
    let fd = dir.as_raw_fd();
    // SAFETY: both names are live, single components on the same fd.
    #[cfg(target_os = "linux")]
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            fd,
            temp.as_ptr(),
            fd,
            name.as_ptr(),
            libc::RENAME_NOREPLACE,
        ) as i32
    };
    // SAFETY: as above.
    #[cfg(target_os = "macos")]
    let rc = unsafe { libc::renameatx_np(fd, temp.as_ptr(), fd, name.as_ptr(), libc::RENAME_EXCL) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Whether a file system such as ExFAT lacks an operation, rather than refuses it here.
fn unsupported(error: &io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| {
        [libc::EINVAL, libc::ENOSYS, libc::ENOTSUP, libc::EOPNOTSUPP].contains(&code)
    })
}

/// Name a new file where the file system cannot rename without replacing. An
/// empty file takes the name first, which fails if anything is there, and only
/// that one is replaced.
fn claim_new(dir: &File, temp: &CStr, name: &CStr, reach: Reach) -> io::Result<()> {
    let flags = libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY;
    let claim = create(dir, name, flags, reach, 0o666)?;
    let own = || {
        let now = stat(dir, name)?;
        same_file(&descriptor_stat(&claim)?, &now)?;
        match now.st_size {
            0 => Ok(()),
            _ => Err(io::Error::from(io::ErrorKind::AlreadyExists)),
        }
    };
    #[cfg(test)]
    changes::after_claim();
    // Somebody else's file that came here meanwhile stays.
    own()?;
    let fd = dir.as_raw_fd();
    // SAFETY: both names are live, single components on the same fd.
    if unsafe { libc::renameat(fd, temp.as_ptr(), fd, name.as_ptr()) } < 0 {
        let error = io::Error::last_os_error();
        if own().is_ok() {
            // SAFETY: as above. This removes the empty file made here.
            unsafe { libc::unlinkat(fd, name.as_ptr(), 0) };
        }
        return Err(error);
    }
    Ok(())
}

fn replace(
    dir: &File,
    name: &CStr,
    original: Option<&Original>,
    text: &str,
    deadline: Deadline,
    reach: Reach,
) -> io::Result<()> {
    deadline.check()?;
    let nonce = RandomState::new().hash_one(name);
    let temp = CString::new(format!(".psyche-{nonce:016x}")).unwrap();
    if temp.as_c_str() == name {
        return Err(invalid("staging name collision"));
    }
    // The umask applies to a new file. A replacement stays private until it
    // takes the original's permissions.
    let mode = if original.is_some() { 0o600 } else { 0o666 };
    let flags = libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY;
    let mut file = create(dir, &temp, flags, reach, mode)?;
    let mut update = || {
        for chunk in text.as_bytes().chunks(64 * 1024) {
            deadline.check()?;
            file.write_all(chunk)?;
        }
        if let Some(old) = original {
            let mode = old.file.metadata()?.mode() & 0o777;
            // ExFAT gives every file the same mode and can refuse to set one.
            if file.metadata()?.mode() & 0o777 != mode {
                file.set_permissions(Permissions::from_mode(mode))?;
            }
        }
        file.sync_all()?;
        #[cfg(test)]
        changes::after_staging();
        unchanged(&descriptor_stat(&file)?, &stat(dir, &temp)?)?;
        deadline.check()?;
        let fd = dir.as_raw_fd();
        if let Some(old) = original {
            // A fresh fstat of the original descriptor would also see an
            // in-place save. Compare the name to the pre-read snapshot.
            unchanged(&old.before, &stat(dir, name)?)?;
            deadline.check()?;
            // SAFETY: both names are live, single components on the same fd.
            if unsafe { libc::renameat(fd, temp.as_ptr(), fd, name.as_ptr()) } < 0 {
                return Err(io::Error::last_os_error());
            }
            return Ok(());
        }
        // Refuse a concurrently created target.
        match rename_new(dir, &temp, name) {
            Err(error) if unsupported(&error) => claim_new(dir, &temp, name, reach),
            done => done,
        }
    };
    let outcome = update();
    if outcome.is_err() {
        // SAFETY: unlinkat removes only the staging name, never its referent.
        unsafe { libc::unlinkat(dir.as_raw_fd(), temp.as_ptr(), 0) };
    }
    outcome
}

pub(crate) fn write_file(path: &str, content: &str, reach: Reach) -> Result<String, String> {
    let path = &*named_path(path)?;
    result(path, |deadline| {
        if content.len() > MAX_BYTES {
            return Err(too_large());
        }
        let (dir, name) = parent(&destination(path, reach)?, true, reach)?;
        KEPT.creating(&dir, &name)?;
        let original = match open_regular(&dir, &name, libc::O_WRONLY, reach) {
            Ok(file) => Some(file),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        replace(&dir, &name, original.as_ref(), content, deadline, reach)?;
        Ok(format!("Wrote {} bytes to {path}", content.len()))
    })
}

/// Keep the text that failed. Sorting for the search loses its edit number.
#[derive(Debug)]
enum Fault<'a> {
    Missing(&'a str),
    Repeated(&'a str),
    Other(io::Error),
}

impl From<io::Error> for Fault<'_> {
    fn from(error: io::Error) -> Self {
        Self::Other(error)
    }
}

impl std::fmt::Display for Fault<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(_) => f.write_str("no match"),
            Self::Repeated(_) => f.write_str("match is not unique"),
            Self::Other(error) => error.fmt(f),
        }
    }
}

impl Fault<'_> {
    /// Name the edit and show the file text it most likely meant.
    fn explain(self, original: &str, edits: &[(&str, &str)], deadline: Deadline) -> io::Error {
        let (Self::Missing(old) | Self::Repeated(old)) = self else {
            let Self::Other(error) = self else {
                unreachable!()
            };
            return error;
        };
        let index = edits
            .iter()
            .position(|(text, _)| std::ptr::eq(*text, old))
            .unwrap_or_default();
        let mut message = format!("edits[{index}].oldText: {self}");
        match self {
            Self::Missing(_) => match closest(original, old, deadline) {
                Some(context) => message.push_str(&context),
                None => message.push_str(". No similar text in the file. Read it again"),
            },
            _ => {
                let start = original.find(old).unwrap_or_default();
                let next = start + old.chars().next().map_or(0, char::len_utf8);
                let again = original[next..].find(old).map_or(start, |at| next + at);
                let line = |at: usize| original[..at].matches('\n').count() + 1;
                message.push_str(&format!(
                    ". It matches at lines {} and {}. Include more surrounding text",
                    line(start),
                    line(again)
                ));
            }
        }
        invalid(&message)
    }
}

/// Find the line where the requested text comes closest and first differs.
fn closest(original: &str, old: &str, deadline: Deadline) -> Option<String> {
    const RUN: usize = 64;
    const WIDTH: usize = 160;
    let shared = |a: &str, b: &str| {
        let front = a.bytes().zip(b.bytes()).take_while(|(a, b)| a == b).count();
        let left = a.len().min(b.len()) - front;
        let back = a.bytes().rev().zip(b.bytes().rev()).take(left);
        front + back.take_while(|(a, b)| a == b).count()
    };
    let wanted: Vec<&str> = old
        .trim()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(RUN)
        .collect();
    let lines: Vec<&str> = original.lines().collect();
    let first = *wanted.first()?;
    // (matching lines, shared bytes of the first difference, its line index)
    let mut best = (0, 0, 0);
    for start in 0..lines.len() {
        deadline.check().ok()?;
        let mut run = 0;
        let mut last = start;
        let mut at = start;
        let mut partial = 0;
        while let (Some(want), Some(line)) = (wanted.get(run), lines.get(at)) {
            let line = line.trim();
            if line.is_empty() && at != start {
                at += 1;
                continue;
            }
            last = at;
            if line != *want {
                partial = shared(line, want);
                break;
            }
            run += 1;
            at += 1;
        }
        if (run, partial) > (best.0, best.1) {
            best = (run, partial, last);
        }
    }
    let (run, partial, at) = best;
    if run == 0 && partial * 3 < first.len() {
        return None;
    }
    let mut text = if run == wanted.len() {
        ". Only whitespace differs. Closest text:".to_owned()
    } else {
        format!(". Closest text, first differing at line {}:", at + 1)
    };
    for (index, line) in lines
        .iter()
        .enumerate()
        .take(at + 2)
        .skip(at.saturating_sub(1))
    {
        let end = line.floor_char_boundary(WIDTH);
        let more = if end < line.len() { "…" } else { "" };
        text.push_str(&format!("\n{}: {}{more}", index + 1, &line[..end]));
    }
    Some(text)
}

// Index an eight-byte prefix of each long match. A matching window only
// selects candidates; check every byte before accepting a position. Scan
// overlapping windows so a repeated match cannot hide behind the first.
fn locate_long<'a>(
    original: &str,
    ranges: &mut [(usize, &'a str, &str)],
    deadline: Deadline,
) -> Result<(), Fault<'a>> {
    if ranges.len() <= 32 || ranges[0].1.len() < 8 {
        for (position, old, _) in ranges {
            deadline.check()?;
            #[cfg(test)]
            matcher::scan();
            let start = original.find(*old).ok_or(Fault::Missing(old))?;
            let next = start + old.chars().next().unwrap().len_utf8();
            if original[next..].contains(*old) {
                return Err(Fault::Repeated(old));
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
    for (&(position, old, _), duplicate) in ranges.iter().zip(repeated) {
        if position == usize::MAX {
            return Err(Fault::Missing(old));
        }
        if duplicate {
            return Err(Fault::Repeated(old));
        }
    }
    Ok(())
}

// For large batches, avoid scanning the whole file once per short pattern.
// A valid batch is prefix-free: matching both a word and its prefix would
// violate uniqueness or overlap. Thus one binary search per character finds
// every short match. At most sqrt(n) longer patterns can fit in n bytes.
fn locate<'a>(
    original: &str,
    ranges: &mut [(usize, &'a str, &str)],
    deadline: Deadline,
) -> Result<(), Fault<'a>> {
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
            return Err(invalid("edits overlap or match is not unique").into());
        }
        for (i, (start, _)) in original.char_indices().enumerate() {
            if i % 1024 == 0 {
                deadline.check()?;
            }
            let suffix = &original[start..];
            let index = short.partition_point(|&(_, old, _)| old <= suffix);
            if index != 0 && suffix.starts_with(short[index - 1].1) {
                let (position, old, _) = &mut short[index - 1];
                if *position != usize::MAX {
                    return Err(Fault::Repeated(old));
                }
                *position = start;
            }
        }
        if let Some(&(_, old, _)) = short.iter().find(|range| range.0 == usize::MAX) {
            return Err(Fault::Missing(old));
        }
    }
    Ok(())
}

pub(crate) fn edit_file(
    path: &str,
    edits: &[(&str, &str)],
    reach: Reach,
) -> Result<String, String> {
    let path = &*named_path(path)?;
    result(path, |deadline| {
        if edits.is_empty() {
            return Err(invalid("provide at least one edit"));
        }
        let (dir, name) = parent(&destination(path, reach)?, false, reach)?;
        let source = load(&dir, &name, reach)?;
        if source.before.st_size > MAX_BYTES as i64 {
            return Err(too_large());
        }
        let (original, more) = prefix(
            &mut BufReader::new(&source.file),
            usize::MAX,
            MAX_BYTES,
            deadline,
        )?;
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
        locate(&original, &mut ranges, deadline)
            .map_err(|fault| fault.explain(&original, edits, deadline))?;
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
        replace(&dir, &name, Some(&source), &output, deadline, reach)?;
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

    fn finish(mut self, pending: Pending) -> String {
        let path_limit = pending
            .cutoff
            .as_deref()
            .is_some_and(|p| p.len() >= libc::PATH_MAX as usize);
        let limited = self.partial || (!path_limit && pending.cutoff.is_some());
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
                    return self.text;
                }
                header = notice();
            }
            header.push('\n');
            header.push_str(&skipped);
        }
        if !header.is_empty() {
            prepend_notice(&mut self.text, header);
        }
        self.text
    }
}

pub(crate) fn list_output(path: &str, reach: Reach) -> Result<String, String> {
    let path = &*named_path(path)?;
    result(path, |deadline| {
        let dir = directory(&route(path, reach)?, false, reach)?;
        let mut pending = Pending::new();
        entries(&dir, deadline, |name| {
            pending.push(name);
            Ok(())
        })?;
        let mut output = Output::default();
        while let Some(name) = pending.pop() {
            deadline.check()?;
            let component = CString::new(name.as_bytes()).unwrap();
            let info = match stat(&dir, &component) {
                // Another program removed it after the folder was read.
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            let is_dir = info.st_mode & libc::S_IFMT == libc::S_IFDIR;
            if !output.row(&[&name, if is_dir { "/" } else { "" }]) {
                break;
            }
        }
        Ok(output.finish(pending))
    })
}

/// What a search accepts, matched against a path or one line without its end.
enum Query<'a> {
    Name(&'a str),
    /// Every file, apart from those that tools made or hid.
    Any,
    Line(Regex),
}

impl<'a> Query<'a> {
    fn new(pattern: &'a str, names: bool) -> io::Result<Self> {
        if pattern.is_empty() {
            return Err(invalid("provide a nonempty search string"));
        }
        if names {
            return Ok(Self::Name(pattern));
        }
        // Source text such as `call(` is often not a valid expression.
        Regex::new(pattern)
            .or_else(|_| Regex::new(&regex::escape(pattern)))
            .map(Self::Line)
            .map_err(|_| invalid("search pattern is too large"))
    }
}

/// Search paths or UTF-8 lines. Skip links, special files and non-UTF-8
/// content during a walk. Explicit unsafe targets fail closed.
pub(crate) fn search_output(
    path: &str,
    query: &str,
    names: bool,
    reach: Reach,
) -> Result<String, String> {
    let path = &*named_path(path)?;
    result(path, |deadline| {
        let (output, pending) = walk(path, &Query::new(query, names)?, reach, deadline)?;
        Ok(output.finish(pending))
    })
}

/// A scorer reads this much of how a file begins.
const SNIPPET: usize = 200;
/// Files below such folders repeat what is written elsewhere or belong to a
/// tool. A search reads them only if its path names the folder or leads into it.
const MADE: [&str; 6] = [
    ".git",
    ".venv",
    "__pycache__",
    "node_modules",
    "target",
    "venv",
];

/// Text that a program wrote for another program. Its few lines are very long.
const WRITTEN: [&str; 6] = [
    ".svg",
    ".map",
    ".min.js",
    ".min.mjs",
    ".min.css",
    ".min.html",
];

/// Whether a search for lines passes this file by unless its path names it.
fn generated(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    WRITTEN.iter().any(|end| name.ends_with(end))
}

/// A search shows this much of a line, which is more than people write in one.
const WIDTH: usize = 2 * 1024;

/// The part of a very long line around its first match, and what stands for the
/// rest of it before and after.
fn clip(line: &str, at: usize) -> (String, &str, String) {
    if line.len() <= WIDTH {
        return (String::new(), line, String::new());
    }
    let start = at.saturating_sub(WIDTH / 4).min(line.len() - WIDTH);
    let start = line.ceil_char_boundary(start);
    let end = line.floor_char_boundary(start + WIDTH);
    let cut = |bytes: usize| match bytes {
        0 => String::new(),
        bytes => format!("[… {bytes} bytes of this line left out]"),
    };
    (cut(start), &line[start..end], cut(line.len() - end))
}

/// The files that may fit a description, the likeliest first by the words that
/// stand in their path and opening. A `long` list is for a host that scores it
/// and says how each file begins. Any other names only the paths.
pub(crate) fn described(
    path: &str,
    pattern: Option<&str>,
    about: &str,
    long: bool,
    reach: Reach,
) -> Result<String, String> {
    let path = &*named_path(path)?;
    result(path, |deadline| {
        let query = pattern.map_or(Query::Any, Query::Name);
        let (output, pending) = walk(path, &query, reach, deadline)?;
        let listed = output.finish(pending);
        let (notices, paths): (Vec<&str>, Vec<&str>) =
            (listed.lines()).partition(|line| spotlight::notice(line));
        if paths.is_empty() {
            return Ok(notices.join("\n"));
        }
        let wanted = spotlight::stems(about);
        let mut found: Vec<(usize, &str, String)> = (paths.into_iter())
            .map(|path| {
                // A file that cannot be read still has a name.
                let opening = deadline
                    .check()
                    .and_then(|()| opening(path, reach, deadline))
                    .unwrap_or_default();
                let (name, text) = (path.to_lowercase(), opening.to_lowercase());
                let hit = |word: &String| {
                    3 * usize::from(name.contains(word)) + usize::from(text.contains(word))
                };
                let fit = wanted.iter().map(hit).sum();
                let opening = match passage(&opening, &wanted).filter(|_| long) {
                    Some(passage) => format!("{}\t{passage}", snippet(&opening)),
                    None if long => snippet(&opening),
                    None => String::new(),
                };
                (fit, path, opening)
            })
            .collect();
        found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
        for (_, _, opening) in found.iter_mut().skip(spotlight::QUOTED) {
            opening.truncate(opening.find('\t').unwrap_or(opening.len()));
        }
        Ok(spotlight::candidates(&found, &notices, long))
    })
}

/// The neighbouring lines of an opening in which most of the words stand, on one
/// line. `None` if none of them stands there.
fn passage(opening: &str, wanted: &[String]) -> Option<String> {
    const LINES: usize = 5;
    const LENGTH: usize = 400;
    let lines: Vec<&str> = opening.lines().collect();
    let lower = opening.to_lowercase();
    let hits: Vec<Vec<bool>> = (lower.lines())
        .map(|line| wanted.iter().map(|word| line.contains(word)).collect())
        .collect();
    let fit = |from: usize| {
        let near = &hits[from..hits.len().min(from + LINES)];
        (0..wanted.len())
            .filter(|word| near.iter().any(|line| line[*word]))
            .count()
    };
    let from = (0..hits.len().min(lines.len())).max_by_key(|at| (fit(*at), Reverse(*at)))?;
    if fit(from) == 0 {
        return None;
    }
    // Begin with a line that has one of them.
    let from = (from..hits.len()).find(|at| hits[*at].contains(&true))?;
    let near = lines.get(from..lines.len().min(from + LINES))?;
    let near: Vec<_> = near.iter().map(|line| line.trim()).collect();
    let text = near.join(" ");
    let clean = |c: char| if c.is_control() { ' ' } else { c };
    Some(text.chars().map(clean).take(LENGTH).collect())
}

/// How a text file begins. Empty for one of another kind.
fn opening(path: &str, reach: Reach, deadline: Deadline) -> io::Result<String> {
    let (parent, name) = parent(path, false, reach)?;
    let info = named(&parent, &name, reach)?;
    if !regular(&info) {
        return Ok(String::new());
    }
    let file = open(&parent, &name, libc::O_RDONLY, reach)?;
    same_file(&info, &descriptor_stat(&file)?)?;
    let mut bytes = Vec::new();
    file.take(HEAD).read_to_end(&mut bytes)?;
    deadline.check()?;
    if bytes.contains(&0) {
        return Ok(String::new());
    }
    let whole = match std::str::from_utf8(&bytes) {
        Ok(text) => text.len(),
        // The end of a longer text can cut a letter.
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        Err(_) => 0,
    };
    bytes.truncate(whole);
    Ok(String::from_utf8(bytes).unwrap_or_default())
}

/// The first words of a file on one line, without comment signs and licences.
fn snippet(opening: &str) -> String {
    let mut out = String::new();
    for line in opening.lines() {
        let line = line.trim_matches(|c: char| c.is_whitespace() || "/*#!<>-=;\"'".contains(c));
        if line.is_empty()
            || ["SPDX-", "Copyright", "Licensed"]
                .iter()
                .any(|w| line.starts_with(w))
        {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.extend(line.chars().map(|c| if c.is_control() { ' ' } else { c }));
        if out.len() >= SNIPPET {
            out.truncate(out.floor_char_boundary(SNIPPET));
            break;
        }
    }
    out
}

fn walk(
    path: &str,
    query: &Query<'_>,
    reach: Reach,
    deadline: Deadline,
) -> io::Result<(Output, Pending)> {
    let route = route(path, reach)?;
    let mut start = route.start.trim_start_matches('.').to_owned();
    let parts: Vec<_> = route.parts.iter().map(|p| p.to_str().unwrap()).collect();
    start.push_str(&parts.join("/"));
    let mut pending = Pending::new();
    pending.push(&start);
    let mut output = Output::default();
    while let Some(base) = pending.pop() {
        match search_path(&base, query, reach, &mut pending, &mut output, deadline) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => output.skipped += 1,
            // A build or an editor can remove what the walk has just found. Only
            // the place that the caller named has to be there.
            Err(e) if e.kind() == io::ErrorKind::NotFound && *base != *start => {}
            Err(e) if e.kind() == io::ErrorKind::TimedOut && deadline.check().is_err() => {
                output.timed_out = true;
                break;
            }
            Err(e) => return Err(e),
        }
    }
    Ok((output, pending))
}

// Return false only when the output buffer cannot accept another row.
fn search_path(
    base: &str,
    query: &Query<'_>,
    reach: Reach,
    pending: &mut Pending,
    output: &mut Output,
    deadline: Deadline,
) -> io::Result<bool> {
    deadline.check()?;
    let named_path = base.trim_end_matches('/');
    let dir = if named_path.is_empty() {
        File::open(if base.is_empty() { "." } else { "/" })?
    } else {
        let (parent, name) = parent(named_path, false, reach)?;
        let info = named(&parent, &name, reach)?;
        deadline.check()?;
        if regular(&info) {
            let lines = match query {
                Query::Name(text) => return Ok(!base.contains(text) || output.row(&[base])),
                Query::Any => return Ok(output.row(&[base])),
                Query::Line(lines) => lines,
            };
            let file = open(&parent, &name, libc::O_RDONLY, reach)?;
            same_file(&info, &descriptor_stat(&file)?)?;
            let (text, more) =
                match prefix(&mut BufReader::new(file), usize::MAX, MAX_BYTES, deadline) {
                    Ok(page) => page,
                    Err(e) if e.kind() == io::ErrorKind::InvalidData => return Ok(true),
                    Err(e) => return Err(e),
                };
            output.partial |= more;
            let mut rows = text.lines().enumerate().peekable();
            while let Some((index, line)) = rows.next() {
                deadline.check()?;
                let Some(found) = lines.find(line) else {
                    continue;
                };
                let (before, shown, after) = clip(line, found.start());
                if !output.row(&[
                    base,
                    ":",
                    &(index + 1).to_string(),
                    ":",
                    &before,
                    shown,
                    &after,
                ]) {
                    return Ok(false);
                }
                // A clipped match must never become an interior fragment.
                if more && !text.ends_with('\n') && rows.peek().is_none() {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        open(&parent, &name, libc::O_DIRECTORY | libc::O_RDONLY, reach)?
    };
    let separator = if base.is_empty() || base.ends_with('/') {
        ""
    } else {
        "/"
    };
    let any = matches!(query, Query::Any);
    let inside = matches!(query, Query::Line(_));
    entries(&dir, deadline, |child| {
        if any && (child.starts_with('.') || MADE.contains(&child)) {
            return Ok(());
        }
        #[cfg(test)]
        changes::before_child();
        let info = match stat(&dir, &CString::new(child).unwrap()) {
            Ok(info) => info,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                output.skipped += 1;
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        if info.st_mode & libc::S_IFMT == libc::S_IFDIR {
            if MADE.contains(&child) {
                return Ok(());
            }
            pending.push(&format!("{base}{separator}{child}/"));
        } else if regular(&info) && !(inside && generated(child)) {
            pending.push(&format!("{base}{separator}{child}"));
        }
        Ok(())
    })?;
    Ok(true)
}

#[cfg(test)]
fn read(path: &str, offset: usize, limit: usize) -> Result<String, String> {
    read_output(path, offset, Some(limit), false, Reach::Session)
}

#[cfg(test)]
fn search(path: &str, query: &str, names: bool) -> Result<String, String> {
    search_output(path, query, names, Reach::Session)
}

#[cfg(test)]
fn ls(path: &str) -> Result<String, String> {
    list_output(path, Reach::Session)
}

#[cfg(test)]
fn write(path: &str, content: &str) -> Result<String, String> {
    write_file(path, content, Reach::Session)
}

#[cfg(test)]
fn edit(path: &str, edits: &[(&str, &str)]) -> Result<String, String> {
    edit_file(path, edits, Reach::Session)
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

    #[test]
    fn a_passage_is_where_most_of_the_words_stand() {
        let text = "//! Ports\nuse upload;\n\n\n\n\n\nfn send() {\n\t// Retry an upload.\n}\n";
        let wanted = ["retr", "uplo"].map(String::from);
        let found = passage(text, &wanted).unwrap();
        assert!(found.starts_with("// Retry an upload."), "{found}");
        assert!(passage(text, &["crane".into()]).is_none());
        assert!(passage("", &wanted).is_none() && passage(text, &[]).is_none());
        let long = format!("upload {}", "가".repeat(2_000));
        assert_eq!(passage(&long, &wanted).unwrap().chars().count(), 400);
    }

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
            assert!(parent(path, false, Reach::Session).is_err());
        }
        assert!(write(&tree.path("new/../other"), "bad").is_err());
        assert_eq!(ls(&tree.0).unwrap(), "");
        assert!(route(".", Reach::Session).unwrap().parts.is_empty());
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
        let fifo = CString::new(tree.path("fifo")).unwrap();
        // SAFETY: the path is a live C string within the test directory.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        for leaf in ["link", "dir/file", "fifo"] {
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

    // A package manager such as pnpm links each file from a shared store.
    #[test]
    fn a_hard_linked_file_is_read_found_and_edited_without_changing_its_other_name() {
        let store = Tree::new();
        let project = Tree::new();
        let original = store.path("index.js");
        fs::write(&original, "let a = 1;").unwrap();
        let path = project.path("index.js");
        for change in [
            (|path| edit(path, &[("1", "2")])) as fn(&str) -> _,
            |path| write(path, "let a = 2;"),
        ] {
            fs::hard_link(&original, &path).unwrap();
            assert_eq!(read(&path, 1, 1).unwrap(), "let a = 1;");
            let hit = format!("{path}:1:let a = 1;");
            assert_eq!(search(&project.0, "let a", false).unwrap(), hit);
            assert_eq!(search(&path, "let a", false).unwrap(), hit);
            assert_eq!(search(&project.0, "index", true).unwrap(), path);
            change(&path).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), "let a = 2;");
            assert_eq!(fs::read_to_string(&original).unwrap(), "let a = 1;");
            fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn swapped_parent_cannot_redirect_an_open_directory() {
        let tree = Tree::new();
        let other = Tree::new();
        let path = tree.path("sub/file");
        write(&path, "inside").unwrap();
        let (dir, name) = parent(&path, false, Reach::Session).unwrap();
        let old = load(&dir, &name, Reach::Session).unwrap();
        fs::rename(tree.path("sub"), tree.path("moved")).unwrap();
        symlink(format!("../{}", other.0), tree.path("sub")).unwrap();
        let deadline = Deadline::new();
        replace(&dir, &name, Some(&old), "changed", deadline, Reach::Session).unwrap();
        assert_eq!(ls(&other.0).unwrap(), "");
        assert_eq!(read(&tree.path("moved/file"), 1, 1).unwrap(), "changed");
    }

    #[test]
    fn lists_one_level_and_searches_in_path_order() {
        let tree = Tree::new();
        let a = tree.path("a.txt");
        let z = tree.path("z/file.txt");
        write(&z, ".*").unwrap();
        write(&a, "ignore\n.*\n.* too").unwrap();
        fs::write(tree.path("binary"), [0xff]).unwrap();
        assert_eq!(ls(&tree.0).unwrap(), "a.txt\nbinary\nz/");
        assert_eq!(search(&tree.0, ".txt", true).unwrap(), format!("{a}\n{z}"));
        assert_eq!(
            search(&tree.0, r"^\.\*", false).unwrap(),
            format!("{a}:2:.*\n{a}:3:.* too\n{z}:1:.*")
        );
        assert_eq!(search(&z, r"\.\*", false).unwrap(), format!("{z}:1:.*"));
        assert_eq!(
            search(&tree.0, "ig(n|m)ore$", false).unwrap(),
            format!("{a}:1:ignore")
        );
        // An invalid expression still finds the text as written.
        write(&z, "call(x)").unwrap();
        assert_eq!(
            search(&z, "call(", false).unwrap(),
            format!("{z}:1:call(x)")
        );
    }

    #[test]
    fn a_search_enters_made_folders_only_when_its_path_names_them() {
        let tree = Tree::new();
        let source = tree.path("src/main.rs");
        let hidden = tree.path(".github/ci.yml");
        let setting = tree.path(".env");
        // Only folders are left out. A file may have any name.
        let named = tree.path("src/target");
        let kept = [&setting, &hidden, &source, &named];
        for path in kept {
            write(path, "needle").unwrap();
        }
        let big = format!("{}\nneedle", "needle ".repeat(MAX_BYTES / 7));
        for folder in MADE {
            for at in ["", "crates/one/"] {
                fs::create_dir_all(tree.path(&format!("{at}{folder}/deep"))).unwrap();
                fs::write(tree.path(&format!("{at}{folder}/deep/needle.txt")), &big).unwrap();
            }
        }
        let lines = kept.map(|path| format!("{path}:1:needle")).join("\n");
        assert_eq!(search(&tree.0, "needle", false).unwrap(), lines);
        assert_eq!(search(&tree.0, "needle.txt", true).unwrap(), "");
        assert_eq!(search(&tree.0, "target", true).unwrap(), named);
        for folder in MADE {
            let file = tree.path(&format!("{folder}/deep/needle.txt"));
            for path in [folder.to_owned(), format!("{folder}/deep")] {
                let path = tree.path(&path);
                assert_eq!(search(&path, "needle.txt", true).unwrap(), file);
                let hits = search(&path, "needle", false).unwrap();
                assert!(hits.contains(&format!("{file}:1:needle")), "{folder}");
            }
        }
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
        assert!(hits.len() < 2 * WIDTH, "{}", hits.len());
        let (shown, _) = hits.split_once("[… ").unwrap();
        assert!(shown.ends_with('x') && hits.ends_with(" bytes of this line left out]"));
        assert_eq!(search(&file, "last", false).unwrap(), notice());
    }

    #[test]
    fn a_long_read_ends_with_a_whole_line_and_says_where_to_go_on() {
        let tree = Tree::new();
        let file = tree.path("log");
        let long = |offset, limit| read_output(&file, offset, limit, true, Reach::Session);
        let text: String = (1..=9000)
            .map(|n| format!("줄 {n}: {}\n", "x".repeat(60)))
            .collect();
        fs::write(&file, &text).unwrap();
        let (mut offset, mut all, mut pages) = (1, String::new(), 0);
        // Every page holds more than an ordinary one.
        loop {
            let page = long(offset, None).unwrap();
            assert!(page.len() <= excerpt::MOST);
            pages += 1;
            let Some((lines, next)) = page.rsplit_once("[next offset: ") else {
                all.push_str(&page);
                break;
            };
            assert!(lines.ends_with('\n') && lines.len() > excerpt::MOST - 200);
            all.push_str(lines);
            offset = next.strip_suffix(']').unwrap().parse().unwrap();
        }
        assert!(all == text && pages == 3, "{pages}");
        assert_eq!(long(5, Some(7)), read(&file, 5, 7));
        assert!(long(9001, None).is_err());
        // Without scores the same lines and the same next offset remain.
        for (offset, limit) in [
            (1, None),
            (5, Some(7)),
            (3000, None),
            (8000, None),
            (1, Some(5000)),
        ] {
            let mut about = serde_json::json!({"path":file,"about":"a","offset":offset});
            if let Some(limit) = limit {
                about["limit"] = limit.into();
            }
            let page = long(offset, limit).unwrap();
            let page = spotlight::ordinary(("read", &about.to_string()), &page).unwrap_or(page);
            let plain = read(&file, offset, limit.unwrap_or(DEFAULT_LIMIT)).unwrap();
            assert!(page == plain, "{offset} {limit:?}");
        }
        // Lines so long that an ordinary page is more than one score takes.
        fs::write(&file, format!("{}\n", "y".repeat(200)).repeat(3000)).unwrap();
        let plain = read(&file, 1, DEFAULT_LIMIT).unwrap();
        assert!(plain.len() > excerpt::MOST && plain.ends_with("[next offset: 2001]"));
        assert_eq!(long(1, None).unwrap(), plain);

        // No line that fits, or something else than text behind the usual page.
        fs::write(&file, "x".repeat(excerpt::MOST + 1) + "\nlast").unwrap();
        assert_eq!(long(1, None), read(&file, 1, DEFAULT_LIMIT));
        let mut bytes = b"text\n".repeat(DEFAULT_LIMIT + 1);
        bytes.push(0xff);
        fs::write(&file, &bytes).unwrap();
        assert!(long(1, None).unwrap().ends_with("[next offset: 2001]"));
        fs::write(&file, b"%PDF-1.7\n\xff\xfe").unwrap();
        assert_eq!(long(1, None), read(&file, 1, DEFAULT_LIMIT));
        assert!(long(1, None).is_err());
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
            assert_eq!(capture, format!("{}\na\nb", notice()));
        }
    }

    #[test]
    fn combined_rows_cannot_exceed_result_limit() {
        let mut output = Output::default();
        let part = "a".repeat(MAX_BYTES / 2);
        assert!(output.row(&[&part]));
        assert!(!output.row(&[&part]));
        let result = output.finish(Pending::new());
        assert!(result.len() <= MAX_BYTES);
        assert!(result.starts_with(&format!("{}\n{part}", notice())));
        assert!(result.ends_with('a'));
    }

    /// No worker hands over a byte more than a request can carry.
    #[test]
    fn a_media_file_of_exactly_the_limit_is_whole_and_one_more_byte_is_refused() {
        for (name, size) in [("fits", media::LIMIT), ("over", media::LIMIT + 1)] {
            let path =
                std::env::temp_dir().join(format!("psyche-{}-{name}.pdf", std::process::id()));
            let mut file = File::create(&path).unwrap();
            file.write_all(b"%PDF-1.7").unwrap();
            file.set_len(size).unwrap();
            let found = media_file(path.to_str().unwrap(), Reach::Any);
            std::fs::remove_file(&path).unwrap();
            match found {
                Ok(bytes) => assert_eq!(bytes.unwrap().len() as u64, media::LIMIT, "{name}"),
                Err(why) => assert!(size > media::LIMIT && why.contains("45 MiB"), "{why}"),
            }
        }
    }
}
