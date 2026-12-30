// SPDX-License-Identifier: AGPL-3.0-only
//! Hide kept folders and freeze kept files for one shell and its children.
//!
//! A private mount namespace does this without a visible difference. The caller
//! decides what to do where the system does not let an ordinary account have one,
//! or a replaceable link leads to a kept path.
use psys_tools::Kept;
use std::ffi::{CStr, CString};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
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
