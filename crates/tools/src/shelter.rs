// SPDX-License-Identifier: AGPL-3.0-only
//! Hide kept folders and freeze kept files for one shell and its children.
//!
//! A private mount namespace does this without a visible difference. Where the
//! system does not let an ordinary account have one, or a replaceable link
//! leads to a kept path, Landlock allows everything beside the kept paths.
//! Landlock cannot take a right away beneath a folder, so that shell cannot
//! add, move or delete entries directly in a folder above a kept path.
use psys_tools::Kept;
use std::ffi::{CStr, CString};
use std::fs::{self, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

fn checked(result: libc::c_long) -> io::Result<libc::c_long> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn name(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)
}

/// Whether the caller can replace this entry of its folder.
fn replaceable(path: &Path) -> bool {
    path.parent().and_then(|p| name(p).ok()).is_some_and(|dir| {
        // SAFETY: the terminated name lives across the call.
        unsafe { libc::access(dir.as_ptr(), libc::W_OK) == 0 }
    })
}

/// Whether [`mount`] will work. A failed attempt leaves a process without a
/// user, so a child tries it first.
pub(crate) fn can_mount(kept: &Kept) -> bool {
    // SAFETY: the worker and this child have a single thread.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        let failed = mount(kept).is_err();
        // SAFETY: end this child without running the worker's destructors.
        unsafe { libc::_exit(failed.into()) };
    }
    let mut status = 0;
    // SAFETY: wait for our own child, writing a live int.
    while pid > 0 && unsafe { libc::waitpid(pid, &raw mut status, 0) } < 0 {
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return false;
        }
    }
    pid > 0 && status == 0
}

/// Enter a namespace where kept files are read-only and kept folders are
/// covered. Executing a program drops the rights this needs, and namespaces
/// the program creates inherit the mounts locked.
pub(crate) fn mount(kept: &Kept) -> io::Result<()> {
    // SAFETY: these calls take no arguments.
    let (user, group) = unsafe { (libc::geteuid(), libc::getegid()) };
    if user == 0 {
        // Root keeps its rights across exec and could undo the mounts.
        return Err(io::ErrorKind::Unsupported.into());
    }
    for file in kept.files() {
        // A link has no mount of its own.
        if file.symlink_metadata()?.is_symlink() && replaceable(file) {
            return Err(io::ErrorKind::Unsupported.into());
        }
    }
    let cwd = std::env::current_dir()?;
    // SAFETY: plain flags in a process with a single thread.
    checked(unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) }.into())?;
    fs::write("/proc/self/setgroups", "deny")?;
    fs::write("/proc/self/uid_map", format!("{user} {user} 1"))?;
    fs::write("/proc/self/gid_map", format!("{group} {group} 1"))?;
    attach(None, Path::new("/"), libc::MS_REC | libc::MS_PRIVATE, None)?;
    // A mount point cannot be renamed or removed. The outermost comes first,
    // so that the others attach to what the shell will see.
    for folder in kept.above().into_iter().filter(|path| replaceable(path)) {
        attach(Some(folder), folder, libc::MS_BIND | libc::MS_REC, None)?;
    }
    for file in kept.files() {
        if !file.symlink_metadata()?.is_symlink() {
            attach(Some(file), file, libc::MS_BIND, None)?;
            read_only(file)?;
        }
    }
    for folder in kept.folders() {
        let flags = libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
        attach(None, folder, flags, Some(c"mode=000,size=4k"))?;
    }
    // The old working folder lies beneath the new mounts.
    std::env::set_current_dir(cwd)
}

fn attach(
    source: Option<&Path>,
    target: &Path,
    flags: libc::c_ulong,
    tmpfs: Option<&CStr>,
) -> io::Result<()> {
    let source = source.map_or_else(|| Ok(c"psyche".to_owned()), name)?;
    let target = name(target)?;
    // SAFETY: every string and the option text live across the call.
    checked(
        unsafe {
            libc::mount(
                source.as_ptr(),
                target.as_ptr(),
                tmpfs.map_or(std::ptr::null(), |_| c"tmpfs".as_ptr()),
                flags,
                tmpfs.map_or(std::ptr::null(), |options| options.as_ptr().cast()),
            )
        }
        .into(),
    )
    .map(drop)
}

fn read_only(path: &Path) -> io::Result<()> {
    // struct mount_attr: attr_set, attr_clr, propagation and userns_fd. An
    // ordinary remount would have to repeat every flag the mount came with.
    let attr = [1_u64, 0, 0, 0];
    let path = name(path)?;
    // SAFETY: the kernel reads the terminated path and the whole attribute.
    checked(unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            libc::AT_FDCWD,
            path.as_ptr(),
            0,
            attr.as_ptr(),
            size_of_val(&attr),
        )
    })
    .map(drop)
}

/// What a path beside or among the kept ones may still be used for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Grant {
    Folder,
    File,
    /// A kept file.
    Read,
}

/// Name everything beneath `base` except the kept paths and the folders above
/// them. Links are left out, because a rule would apply to their target.
pub(crate) fn beside(
    base: &Path,
    kept: &Kept,
    grant: &mut dyn FnMut(&Path, Grant) -> io::Result<()>,
) -> io::Result<()> {
    let above = kept.above();
    let mut open = vec![base.to_owned()];
    while let Some(folder) = open.pop() {
        if kept.folders().any(|path| path == folder) {
            continue;
        }
        if folder != Path::new("/") && !above.contains(folder.as_path()) {
            match grant(&folder, Grant::Folder) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                other => other?,
            }
            continue;
        }
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            let path = entry.path();
            let kind = match entry.file_type() {
                Ok(kind) => kind,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if kind.is_dir() {
                open.push(path);
            } else if !kind.is_symlink() {
                let kept = kept.files().any(|file| file == path);
                let right = if kept { Grant::Read } else { Grant::File };
                match grant(&path, right) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    other => other?,
                }
            }
        }
    }
    Ok(())
}

const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const TRUNCATE: u64 = 1 << 14;
/// Reading and changing files, but not running or listing them.
const HANDLED: u64 = (1 << 15) - 1 - 1 - (1 << 3);

/// Allow an ordinary shell everything except the kept paths.
pub(crate) fn landlock(kept: &Kept) -> io::Result<()> {
    // The third version is the first one that covers truncation.
    // SAFETY: the version query reads no memory. Then the kernel reads the
    // one field given by the size.
    let rules = unsafe {
        let version = checked(libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<u8>(),
            0,
            1,
        ))?;
        if version < 3 {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let handled = HANDLED;
        let fd = checked(libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &raw const handled,
            size_of::<u64>(),
            0,
        ))?;
        OwnedFd::from_raw_fd(fd as i32)
    };
    beside(Path::new("/"), kept, &mut |path, right| {
        let rights = match right {
            Grant::Folder => HANDLED,
            Grant::File => WRITE_FILE | READ_FILE | TRUNCATE,
            Grant::Read => READ_FILE,
        };
        allow(&rules, path, rights)
    })?;
    // SAFETY: plain arguments and a live descriptor.
    unsafe {
        checked(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0).into())?;
        checked(libc::syscall(
            libc::SYS_landlock_restrict_self,
            rules.as_raw_fd(),
            0,
        ))?;
    }
    Ok(())
}

fn allow(rules: &OwnedFd, path: &Path, rights: u64) -> io::Result<()> {
    #[repr(C, packed)]
    struct PathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
        .open(path)?;
    let attr = PathBeneathAttr {
        allowed_access: rights,
        parent_fd: file.as_raw_fd(),
    };
    // SAFETY: both descriptors and the packed path rule live through the call.
    checked(unsafe {
        libc::syscall(
            libc::SYS_landlock_add_rule,
            rules.as_raw_fd(),
            1, // LANDLOCK_RULE_PATH_BENEATH
            &raw const attr,
            0,
        )
    })
    .map(drop)
}
