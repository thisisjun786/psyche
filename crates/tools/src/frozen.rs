// SPDX-License-Identifier: AGPL-3.0-only
//! Keep one shell and its children from changing frozen folders. They still read
//! them, and write everywhere else.
//!
//! Landlock only allows, so this allows writing beside every frozen folder. A
//! folder above one gets no new entries, and no program regains rights that its
//! parent lacks. Modes and times stay outside of what it can hold.
use psys_tools::Kept;
use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const WRITE_FILE: u64 = 1 << 1;
const TRUNCATE: u64 = 1 << 14;
/// Write, remove, make, move and cut. Reading and running are left alone.
const CHANGES: u64 = WRITE_FILE | TRUNCATE | (((1 << 14) - 1) & !((1 << 4) - 1));
/// The first version that holds a file which is only cut short.
const VERSION: libc::c_long = 3;

#[repr(C, packed)]
struct PathBeneath {
    allowed: u64,
    parent: i32,
}

fn checked(result: libc::c_long) -> io::Result<libc::c_long> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn allow(rules: &OwnedFd, path: &Path, rights: u64) -> io::Result<()> {
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
        .open(path);
    let file = match opened {
        // What is gone or closed to this account needs no permission.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(());
        }
        opened => opened?,
    };
    let rule = PathBeneath {
        allowed: rights,
        parent: file.as_raw_fd(),
    };
    // SAFETY: both descriptors and the packed rule live through the call.
    checked(unsafe {
        libc::syscall(
            libc::SYS_landlock_add_rule,
            rules.as_raw_fd(),
            1, // LANDLOCK_RULE_PATH_BENEATH
            &raw const rule,
            0,
        )
    })
    .map(drop)
}

/// Call in a dedicated child right before it becomes the shell.
pub(crate) fn hold(kept: &Kept) -> io::Result<()> {
    // SAFETY: this form only asks for the version.
    let version = checked(unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<u64>(),
            0,
            1, // LANDLOCK_CREATE_RULESET_VERSION
        )
    })?;
    if version < VERSION {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let handled = CHANGES;
    // SAFETY: the kernel reads exactly the one field of the first version.
    let rules = checked(unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &raw const handled,
            size_of::<u64>(),
            0,
        )
    })?;
    // SAFETY: the successful call transferred one descriptor to us.
    let rules = unsafe { OwnedFd::from_raw_fd(rules as i32) };
    let above: BTreeSet<&Path> = kept.frozen().flat_map(|p| p.ancestors().skip(1)).collect();
    for folder in &above {
        // A folder that cannot be listed is at most passed through.
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let passed = above.contains(path.as_path()) || kept.frozen().any(|p| p == path);
            // Where a link leads has an entry of its own.
            if passed || kind.is_symlink() {
                continue;
            }
            let rights = if kind.is_dir() {
                CHANGES
            } else {
                WRITE_FILE | TRUNCATE
            };
            allow(&rules, &path, rights)?;
        }
    }
    for folder in kept.free().into_iter().chain([Path::new("/dev")]) {
        allow(&rules, folder, CHANGES)?;
    }
    // SAFETY: plain flags, and a live descriptor.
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
