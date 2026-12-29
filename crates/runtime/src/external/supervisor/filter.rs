// SPDX-License-Identifier: AGPL-3.0-only
//! Linux x86-64 classic BPF. All argument checks terminate in allow or
//! deny. On a syscall mismatch the accumulator still holds the number.
use libc::*;

pub(super) fn program() -> Vec<sock_filter> {
    const AUDIT_ARCH_X86_64: u32 = 0xc000_003e;
    const DENY: u32 = SECCOMP_RET_ERRNO | EPERM as u32;
    let op = |code: u32, k, jt, jf| sock_filter {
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
        eq(AUDIT_ARCH_X86_64, 1, 0),
        ret(SECCOMP_RET_KILL_PROCESS),
        load(0), // seccomp_data.nr (x32 numbers never match)
        eq(SYS_clone3 as u32, 0, 1),
        ret(SECCOMP_RET_ERRNO | ENOSYS as u32), // glibc falls back to clone
    ];
    // seccomp_data.args starts at offset 16. Match both halves of each
    // 64-bit argument, including null pointers and the flags to clone.
    let mut rule = |nr: c_long, checks: &[sock_filter]| {
        code.push(eq(nr as u32, 0, (checks.len() + 2) as u8));
        code.extend_from_slice(checks);
        code.push(ret(DENY));
        code.push(ret(SECCOMP_RET_ALLOW));
    };
    // Only query our own limits. Never allow a replacement limit.
    rule(
        SYS_prlimit64,
        &[
            load(16),
            eq(0, 0, 6),
            load(20),
            eq(0, 0, 4),
            load(32),
            eq(0, 0, 2),
            load(36),
            eq(0, 1, 0),
        ],
    );
    for (nr, offset) in [(SYS_open, 24), (SYS_openat, 32)] {
        rule(
            nr,
            &[
                load(offset),
                op(BPF_JMP | BPF_JSET | BPF_K, O_PATH as u32, 0, 1),
            ],
        );
    }
    // Only glibc fork and pthread_create. No CLONE_PARENT, namespaces,
    // process group changes or arbitrary termination signals.
    let fork = SIGCHLD | CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID;
    let thread = CLONE_VM
        | CLONE_FS
        | CLONE_FILES
        | CLONE_SIGHAND
        | CLONE_THREAD
        | CLONE_SYSVSEM
        | CLONE_SETTLS
        | CLONE_PARENT_SETTID
        | CLONE_CHILD_CLEARTID;
    for (nr, offset, a, b) in [
        (SYS_clone, 16, fork, thread),
        (SYS_fcntl, 24, F_GETFD, F_GETFL),
    ] {
        rule(
            nr,
            &[
                load(offset + 4),
                eq(0, 0, 3),
                load(offset),
                eq(a as u32, 2, 0),
                eq(b as u32, 1, 0),
            ],
        );
    }

    // Landlock gates file contents. No networking, IPC, signal delivery,
    // metadata mutation, unmediated I/O or privilege changes.
    #[rustfmt::skip]
    let simple = [
        SYS_read, SYS_write, SYS_readv, SYS_writev, SYS_pread64, SYS_pwrite64,
        SYS_close, SYS_lseek, SYS_fstat, SYS_newfstatat, SYS_stat, SYS_lstat,
        SYS_statx, SYS_getdents64, SYS_getcwd, SYS_fsync, SYS_fdatasync,
        SYS_ftruncate, SYS_umask, SYS_poll, SYS_brk, SYS_mmap, SYS_munmap,
        SYS_mremap, SYS_mprotect, SYS_madvise, SYS_arch_prctl, SYS_set_tid_address,
        SYS_set_robust_list, SYS_rseq, SYS_futex, SYS_sched_yield, SYS_rt_sigaction,
        SYS_rt_sigprocmask, SYS_rt_sigreturn, SYS_sigaltstack, SYS_getpid,
        SYS_getppid, SYS_gettid, SYS_getpgrp, SYS_getuid, SYS_geteuid, SYS_getgid,
        SYS_getegid, SYS_getrandom, SYS_clock_gettime, SYS_clock_nanosleep,
        SYS_nanosleep, SYS_gettimeofday, SYS_time, SYS_getrusage, SYS_fork,
        SYS_execve, SYS_wait4, SYS_waitid, SYS_exit, SYS_exit_group, SYS_pipe,
        SYS_pipe2, SYS_epoll_create1, SYS_epoll_ctl, SYS_epoll_wait, SYS_epoll_pwait,
        SYS_eventfd2, SYS_sched_getaffinity,
    ];
    for nr in simple {
        code.push(eq(nr as u32, 0, 1));
        code.push(ret(SECCOMP_RET_ALLOW));
    }
    code.push(ret(DENY));
    code
}
