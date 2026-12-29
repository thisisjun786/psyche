// SPDX-License-Identifier: AGPL-3.0-only
use super::{checked, filter};
use std::{
    fs::OpenOptions,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::OpenOptionsExt,
    },
    path::Path,
};

const EXECUTE: u64 = 1;
const WRITE: u64 = 1 << 1;
const READ: u64 = 1 << 2;
const LIST: u64 = 1 << 3;
const CREATE_FILE: u64 = 1 << 8;
const TRUNCATE: u64 = 1 << 14;

#[repr(C, packed)]
struct PathBeneath {
    rights: u64,
    fd: i32,
}

fn allow(rules: &OwnedFd, path: &Path, rights: u64) -> io::Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(path)?;
    if rights & LIST == 0 && !file.metadata()?.is_file() {
        return Err(io::Error::other("expected a regular runtime file"));
    }
    let rule = PathBeneath {
        rights,
        fd: file.as_raw_fd(),
    };
    // SAFETY: both descriptors and the packed path rule live through the call.
    checked(unsafe {
        libc::syscall(
            libc::SYS_landlock_add_rule,
            rules.as_raw_fd(),
            1,
            &raw const rule,
            0,
        )
    })?;
    Ok(())
}

pub(super) struct Sandbox {
    rules: OwnedFd,
    filter: Vec<libc::sock_filter>,
}

impl Sandbox {
    pub(super) fn new(worker: &Path) -> io::Result<Self> {
        // Require every filesystem right up through ABI 3, including TRUNCATE.
        let handled = (TRUNCATE << 1) - 1;
        // SAFETY: the first ruleset field is a single initialized u64.
        let fd = checked(unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &raw const handled,
                size_of::<u64>(),
                0,
            )
        })?;
        // SAFETY: successful ruleset creation transfers a new descriptor.
        let rules = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        allow(
            &rules,
            Path::new("."),
            READ | LIST | CREATE_FILE | WRITE | TRUNCATE,
        )?;
        allow(&rules, worker, READ | EXECUTE)?;
        allow(
            &rules,
            Path::new("/lib64/ld-linux-x86-64.so.2"),
            READ | EXECUTE,
        )?;
        for name in ["libc.so.6", "libm.so.6", "libgcc_s.so.1", "libstdc++.so.6"] {
            allow(&rules, &Path::new("/lib/x86_64-linux-gnu").join(name), READ)?;
        }
        Ok(Self {
            rules,
            filter: filter::program(),
        })
    }

    pub(super) fn apply(&self) -> io::Result<()> {
        let limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        let mut header = [0x2008_0522_u32, 0]; // Linux capability ABI v3
        let empty = [0_u32; 6];
        let program = libc::sock_fprog {
            len: self.filter.len() as u16,
            filter: self.filter.as_ptr().cast_mut(),
        };
        // SAFETY: buffers and descriptors live through the kernel calls.
        // Keep Command's exec error pipe usable until exec, but pass only
        // stdio to the worker. No capabilities survive into its new session.
        unsafe {
            checked(libc::setsid().into())?;
            checked(libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ))?;
            checked(libc::setrlimit(libc::RLIMIT_CORE, &limit).into())?;
            checked(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0).into())?;
            checked(libc::syscall(
                libc::SYS_capset,
                header.as_mut_ptr(),
                empty.as_ptr(),
            ))?;
            checked(libc::syscall(
                libc::SYS_landlock_restrict_self,
                self.rules.as_raw_fd(),
                0,
            ))?;
            checked(libc::syscall(
                libc::SYS_seccomp,
                libc::SECCOMP_SET_MODE_FILTER,
                0,
                &raw const program,
            ))?;
        }
        Ok(())
    }
}
