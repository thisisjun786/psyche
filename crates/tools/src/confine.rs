// SPDX-License-Identifier: AGPL-3.0-only
//! Modified from `wire/landlock.rs` of the original server, commit 148fd1b20 (Copyright (c) 2026 LINA).
//! The shell requires signal scoping, a fixed runtime and a syscall allowlist
//! in addition to the filesystem rules.
//! Descendants may start new sessions. The worker must remain a child
//! subreaper until all descendants exit and track them across process groups.

/// Call once in a dedicated child with trusted stdio and the session directory
/// already selected. On error exit the child. On success immediately exec sh.
/// With `beside`, leave the kept paths and the folders above them out.
pub(crate) fn restrict_shell(beside: Option<&psys_tools::Kept>) -> Result<(), String> {
    #[cfg(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_pointer_width = "64"
    ))]
    {
        linux::restrict(beside).map_err(|e| format!("shell confinement unavailable: {e}"))
    }
    #[cfg(not(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_pointer_width = "64"
    )))]
    {
        let _ = beside;
        Err("shell confinement requires native x86-64 Linux".into())
    }
}

#[cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    target_pointer_width = "64"
))]
mod linux {
    use psys_tools::Kept;
    use std::fs::OpenOptions;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};

    const EXECUTE: u64 = 1;
    const WRITE_FILE: u64 = 1 << 1;
    const READ_FILE: u64 = 1 << 2;
    const READ_DIR: u64 = 1 << 3;
    const TRUNCATE: u64 = 1 << 14;
    // Handle all rights through ABI 6, including REFER, TRUNCATE and IOCTL_DEV.
    const HANDLED: u64 = (1 << 16) - 1;
    const MAKE_SPECIAL: u64 = (1 << 6) | (1 << 9) | (1 << 10) | (1 << 11);
    const IOCTL_DEV: u64 = 1 << 15;

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
        handled_access_net: u64,
        scoped: u64,
    }

    #[repr(C, packed)]
    struct PathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }

    fn checked(result: libc::c_long) -> io::Result<libc::c_long> {
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(result)
        }
    }

    fn allow(rules: &OwnedFd, path: &Path, rights: u64) -> io::Result<()> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open(path)?;
        if rights == (READ_FILE | EXECUTE) && !file.metadata()?.is_file() {
            return Err(io::Error::other("expected a regular runtime file"));
        }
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
        })?;
        Ok(())
    }

    /// Allow everything beneath `base` except the kept paths and the folders
    /// above them. Links are left out, because a rule would apply to their target.
    fn allow_beside(rules: &OwnedFd, base: PathBuf, kept: &Kept, session: u64) -> io::Result<()> {
        let grant = |path: &Path, rights| match allow(rules, path, rights) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        };
        let above = kept.above();
        let mut open = vec![base];
        while let Some(folder) = open.pop() {
            if kept.folders().any(|path| path == folder) {
                continue;
            }
            if folder != Path::new("/") && !above.contains(folder.as_path()) {
                grant(&folder, session)?;
                continue;
            }
            for entry in std::fs::read_dir(&folder)? {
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
                    let mut rights = EXECUTE | READ_FILE;
                    if !kept.files().any(|file| file == path) {
                        rights |= WRITE_FILE | TRUNCATE;
                    }
                    grant(&path, rights)?;
                }
            }
        }
        Ok(())
    }

    fn runtime(rules: &OwnedFd) -> io::Result<()> {
        allow(rules, Path::new("/bin/sh"), READ_FILE | EXECUTE)?;
        // Non-interactive sh opens this as stdin for background commands.
        allow(rules, Path::new("/dev/null"), READ_FILE)?;
        // Some distributions dispatch coreutils by reading /proc/self/exe.
        // Prefer standalone tools there without granting host link queries.
        if Path::new("/usr/lib/klibc/bin").is_dir() {
            for entry in std::fs::read_dir("/usr/lib")? {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.as_encoded_bytes();
                if name.starts_with(b"klibc-") && name.ends_with(b".so") {
                    allow(rules, &entry.path(), READ_FILE | EXECUTE)?;
                }
            }
        }
        // Resolve the distribution's symlinks once. Never grant a directory
        // containing arbitrary programs, configuration or host credentials.
        for (dirs, files) in [
            ("/usr/bin", "setsid"),
            (
                "/usr/lib/klibc/bin /usr/bin /bin",
                "awk basename cat cmp cp cut date dd diff dirname echo env expr false find \
                 grep head id ln ls mkdir mv od paste printf pwd rm rmdir sed seq sleep sort \
                 stat tail tee test touch tr true uname uniq wc xargs yes",
            ),
            (
                "/lib64 /usr/lib64 /lib/x86_64-linux-gnu /usr/lib/x86_64-linux-gnu",
                "ld-linux-x86-64.so.2 libc.so.6 libm.so.6 libpthread.so.0 libdl.so.2 \
                 libgcc_s.so.1 libacl.so.1 libattr.so.1 libcap.so.2 libselinux.so.1 \
                 libpcre2-8.so.0 libgmp.so.10 libmpfr.so.6 libreadline.so.8 libtinfo.so.6 \
                 libsystemd.so.0 liblzma.so.5 liblz4.so.1 libzstd.so.1 libcrypt.so.1 \
                 libgcrypt.so.20 libgpg-error.so.0 libz.so.1",
            ),
        ] {
            for name in files.split_ascii_whitespace() {
                for dir in dirs.split_ascii_whitespace() {
                    match allow(rules, &Path::new(dir).join(name), READ_FILE | EXECUTE) {
                        Ok(()) => break,
                        Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                        Err(e) => return Err(e),
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn restrict(beside: Option<&Kept>) -> io::Result<()> {
        // No ABI downgrade. The scoped field requires Landlock ABI 6, and
        // isolates both abstract sockets and signals from outside processes.
        let attr = RulesetAttr {
            handled_access_fs: HANDLED,
            handled_access_net: 0,
            scoped: 3,
        };
        // SAFETY: the kernel reads exactly the initialized ruleset structure.
        let fd = checked(unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &raw const attr,
                size_of::<RulesetAttr>(),
                0,
            )
        })?;
        // SAFETY: the successful syscall transferred one descriptor to us.
        let rules = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        let session = HANDLED & !(MAKE_SPECIAL | IOCTL_DEV);
        match beside {
            None => allow(&rules, Path::new("."), session)?,
            Some(kept) => {
                // Listing cannot be allowed for one folder alone, so the names in
                // a kept folder stay visible. Its files stay unreadable.
                allow(&rules, Path::new("."), READ_DIR)?;
                allow_beside(&rules, std::env::current_dir()?, kept, session)?;
            }
        }
        runtime(&rules)?;

        // Landlock does not revoke inherited descriptors. Keep the exec
        // error pipe usable until exec but pass only stdio into the shell.
        // SAFETY: the rules fd and capset buffers are live for these calls.
        unsafe {
            checked(libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 4u32))?;
            checked(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0).into())?;
            // Linux capability ABI v3, current task and two empty sets of
            // (effective, permitted, inheritable) words. Both buffers live
            // through capset. No capabilities survive into the shell.
            let mut header = [0x2008_0522_u32, 0];
            let empty = [0u32; 6];
            checked(libc::syscall(
                libc::SYS_capset,
                header.as_mut_ptr(),
                empty.as_ptr(),
            ))?;
            checked(libc::syscall(
                libc::SYS_landlock_restrict_self,
                rules.as_raw_fd(),
                0,
            ))?;
        }
        let mut filter = filter();
        let program = libc::sock_fprog {
            len: filter.len() as u16,
            filter: filter.as_mut_ptr(),
        };
        // SAFETY: the program and its instruction buffer live through the call.
        checked(unsafe {
            libc::syscall(
                libc::SYS_seccomp,
                libc::SECCOMP_SET_MODE_FILTER,
                0,
                &raw const program,
            )
        })?;
        Ok(())
    }

    fn filter() -> Vec<libc::sock_filter> {
        use libc::*;
        const AUDIT_ARCH: u32 = 0xc000_003e;
        const DENY: u32 = SECCOMP_RET_ERRNO | EPERM as u32;
        let op = |code: u32, k: u32, jt, jf| sock_filter {
            code: code as u16,
            jt,
            jf,
            k,
        };
        let load = |offset| op(BPF_LD | BPF_W | BPF_ABS, offset, 0, 0);
        let eq = |value, yes, no| op(BPF_JMP | BPF_JEQ | BPF_K, value, yes, no);
        let ret = |action| op(BPF_RET | BPF_K, action, 0, 0);
        let mut code = vec![
            load(4), // seccomp_data.arch
            eq(AUDIT_ARCH, 1, 0),
            ret(SECCOMP_RET_KILL_PROCESS),
            load(0), // seccomp_data.nr (x32 numbers never match)
            eq(SYS_clone3 as u32, 0, 1),
            ret(SECCOMP_RET_ERRNO | ENOSYS as u32), // libc falls back to clone
            // glibc getrlimit uses prlimit64(0, resource, NULL, result).
            eq(SYS_prlimit64 as u32, 0, 8),
            load(16),
            eq(0, 0, 5),
            load(32),
            eq(0, 0, 3),
            load(36),
            eq(0, 0, 1),
            ret(SECCOMP_RET_ALLOW),
            ret(DENY),
        ];
        // All matches terminate. On mismatch the accumulator still holds nr.
        // Only ordinary fork/posix_spawn flags, never CLONE_PARENT, namespaces
        // or a user-selected exit signal. No setpgid or signal calls.
        let fork = (SIGCHLD | CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID) as u32;
        let spawn = (SIGCHLD | CLONE_VM | CLONE_VFORK) as u32;
        for (nr, offset, values) in [
            (SYS_clone, 16, &[SIGCHLD as u32, fork, spawn][..]),
            (
                SYS_fcntl,
                24,
                &[
                    F_DUPFD as u32,
                    F_DUPFD_CLOEXEC as u32,
                    F_GETFD as u32,
                    F_SETFD as u32,
                    F_GETFL as u32,
                ][..],
            ),
        ] {
            code.push(eq(nr as u32, 0, values.len() as u8 + 3));
            code.push(load(offset));
            for (i, &value) in values.iter().enumerate() {
                code.push(eq(value, (values.len() - i) as u8, 0));
            }
            code.push(ret(DENY));
            code.push(ret(SECCOMP_RET_ALLOW));
        }
        // Landlock gates opens and directory mutations. Omit unmediated
        // metadata changes (chmod, chown, xattrs, utimensat), readlink,
        // ioctl, IPC, networking, io_uring and all privilege-changing calls.
        #[rustfmt::skip]
        let simple = [
            SYS_read, SYS_write, SYS_readv, SYS_writev, SYS_pread64, SYS_pwrite64,
            SYS_open, SYS_openat, SYS_close, SYS_lseek, SYS_dup, SYS_dup2, SYS_dup3,
            SYS_pipe, SYS_pipe2, SYS_poll, SYS_ppoll, SYS_select, SYS_pselect6,
            SYS_fsync, SYS_fdatasync, SYS_ftruncate, SYS_truncate, SYS_copy_file_range,
            SYS_sendfile, SYS_getdents64, SYS_stat, SYS_lstat, SYS_fstat, SYS_newfstatat,
            SYS_statx, SYS_access, SYS_faccessat, SYS_faccessat2, SYS_getcwd,
            SYS_chdir, SYS_fchdir, SYS_mkdir, SYS_mkdirat, SYS_rmdir, SYS_unlink,
            SYS_unlinkat, SYS_rename, SYS_renameat, SYS_renameat2, SYS_link, SYS_linkat,
            SYS_symlink, SYS_symlinkat, SYS_umask, SYS_brk, SYS_mmap, SYS_munmap,
            SYS_mprotect, SYS_mremap, SYS_madvise, SYS_arch_prctl, SYS_set_tid_address,
            SYS_set_robust_list, SYS_rseq, SYS_futex, SYS_sched_getaffinity, SYS_sched_yield,
            SYS_rt_sigaction, SYS_rt_sigprocmask, SYS_rt_sigreturn, SYS_rt_sigsuspend,
            SYS_rt_sigpending, SYS_sigaltstack, SYS_getpid, SYS_getppid, SYS_gettid,
            SYS_setsid, SYS_getpgrp, SYS_getuid, SYS_geteuid, SYS_getgid, SYS_getegid, SYS_getgroups,
            SYS_getrlimit, SYS_getrusage, SYS_uname, SYS_getrandom, SYS_clock_gettime,
            SYS_clock_nanosleep, SYS_nanosleep, SYS_gettimeofday, SYS_time, SYS_times,
            SYS_fork, SYS_vfork, SYS_execve, SYS_wait4, SYS_waitid, SYS_exit, SYS_exit_group,
        ];
        for nr in simple {
            code.push(eq(nr as u32, 0, 1));
            code.push(ret(SECCOMP_RET_ALLOW));
        }
        code.push(ret(DENY));
        code
    }

    #[cfg(test)]
    mod tests {
        use std::os::unix::fs::symlink;
        use std::os::unix::process::CommandExt;
        use std::process::Command;
        use std::{env, fs};

        #[test]
        fn shell_scope() {
            // Re-exec the test binary so a permanent filter cannot affect
            // another test, even when the harness reuses a thread.
            const CHILD: &str = "PSYCHE_TEST_SHELL_SCOPE";
            if let Some(session) = env::var_os(CHILD) {
                assert_eq!(
                    env::current_dir().unwrap(),
                    fs::canonicalize(session).unwrap()
                );
                super::super::restrict_shell(None).expect("install shell confinement");
                // SAFETY: no user pointers. Signal 0 only queries permission.
                unsafe {
                    assert_eq!(libc::kill(libc::getppid(), 0), -1);
                    // The re-exec child inherited the test runner's process group.
                    assert_ne!(libc::getpid(), libc::getpgrp());
                    assert_eq!(libc::setsid(), libc::getpid());
                    assert_eq!(libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0), -1);
                }
                let err = Command::new("/bin/sh")
                    .env_clear()
                    .env("PATH", "/usr/lib/klibc/bin:/usr/bin:/bin")
                    .args([
                        "-c",
                        "printf ok > allowed && cat allowed | cat && sleep 0 && \
                         /usr/bin/setsid /bin/sh -c 'sleep 0 && ! cat ../outside' && \
                         ! cat ../outside && ! cat link && ! cat /etc/passwd && \
                         ! (printf bad > link) && ! (printf bad > ../outside)",
                    ])
                    .exec();
                panic!("exec shell: {err}");
            }

            // SAFETY: the ABI query reads no user memory.
            let abi = unsafe {
                libc::syscall(
                    libc::SYS_landlock_create_ruleset,
                    std::ptr::null::<u8>(),
                    0,
                    1,
                )
            };
            let dir = env::temp_dir().join(format!("psyche-shell-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            let root = dir.join("session");
            fs::create_dir(&root).unwrap();
            fs::write(dir.join("outside"), "intact").unwrap();
            symlink("../outside", root.join("link")).unwrap();
            let output = Command::new(env::current_exe().unwrap())
                .env_clear()
                .env(CHILD, &root)
                .current_dir(&root)
                .arg("--exact")
                .arg(std::thread::current().name().unwrap())
                .arg("--nocapture")
                .output()
                .unwrap();
            let outside = fs::read(dir.join("outside")).unwrap();
            let allowed = fs::read(root.join("allowed"));
            fs::remove_dir_all(dir).unwrap();
            assert_eq!(outside, b"intact");
            if abi < 6 {
                assert!(!output.status.success());
                assert!(
                    String::from_utf8_lossy(&output.stderr).contains("install shell confinement")
                );
                assert!(allowed.is_err());
            } else {
                assert!(output.status.success(), "{output:?}");
                assert_eq!(allowed.unwrap(), b"ok");
                assert!(output.stdout.ends_with(b"ok"));
            }
        }
    }
}
