# SPDX-License-Identifier: MIT
"""One gated launch per supervisor. Only this process can attest to reaping."""
import ctypes as c
import errno
import fcntl
import os
import resource
import select
import signal
import stat
import sys


LIMIT = 16384
libc = c.CDLL(None, use_errno=True)


def checked(result):
    if result < 0:
        raise OSError(c.get_errno(), "supervisor setup failed")
    return result


class PathRule(c.Structure):
    _layout_ = "ms"
    _pack_ = 1
    _fields_ = [("rights", c.c_uint64), ("fd", c.c_int)]


def landlock(worker):
    # Native x86-64 Linux. Handling TRUNCATE requires at least ABI 3.
    create, add, restrict = 444, 445, 446
    handled = c.c_uint64((1 << 15) - 1)
    rules = checked(libc.syscall(create, c.byref(handled), c.sizeof(handled), 0))

    def allow(path, rights):
        fd = os.open(path, os.O_PATH)
        if not rights & list_dir and not stat.S_ISREG(os.fstat(fd).st_mode):
            raise ValueError("expected a regular runtime file")
        rule = PathRule(rights, fd)
        checked(libc.syscall(add, rules, 1, c.byref(rule), 0))
        os.close(fd)

    execute, write, read, list_dir = 1, 2, 4, 8
    make_reg, truncate = 1 << 8, 1 << 14
    allow(".", read | list_dir | make_reg | write | truncate)
    allow(worker, read | execute)
    allow("/usr/bin/python3", read | execute)
    allow(f"/usr/lib/python3.{sys.version_info.minor}", read | list_dir)
    allow("/lib64/ld-linux-x86-64.so.2", read | execute)
    for name in ("libc.so.6", "libm.so.6", "libz.so.1",
                 "libexpat.so.1", "libgcc_s.so.1", "libstdc++.so.6"):
        allow("/lib/x86_64-linux-gnu/" + name, read)
    checked(libc.syscall(restrict, rules, 0))
    os.close(rules)


class Arg(c.Structure):
    _fields_ = [("index", c.c_uint), ("op", c.c_int),
                ("a", c.c_uint64), ("b", c.c_uint64)]


def seccomp(lib):
    lib.seccomp_init.restype = c.c_void_p
    ctx = c.c_void_p(lib.seccomp_init(0x00050000 | errno.EPERM))
    if not ctx:
        raise RuntimeError("seccomp unavailable")

    def allow(name, *args):
        nr = lib.seccomp_syscall_resolve_name(name.encode())
        if nr < 0:
            raise RuntimeError(name)
        predicates = (Arg * len(args))(*args)
        checked(lib.seccomp_rule_add_array(ctx, 0x7FFF0000, nr, len(args), predicates))

    # No networking, IPC, signal delivery, process group changes or host
    # metadata mutations. Landlock governs file contents, not stat queries.
    for name in """
        read write readv writev pread64 pwrite64 close lseek fstat newfstatat
        stat lstat statx getdents64 getcwd fsync fdatasync ftruncate umask poll
        brk mmap munmap mremap mprotect madvise arch_prctl set_tid_address
        set_robust_list rseq futex sched_yield rt_sigaction rt_sigprocmask
        rt_sigreturn sigaltstack getpid getppid gettid getpgrp getuid geteuid
        getgid getegid getrandom clock_gettime clock_nanosleep nanosleep
        gettimeofday time getrusage fork execve wait4 waitid exit exit_group
    """.split():
        allow(name)
    eq, masked_eq = 4, 7
    for name, index in (("open", 1), ("openat", 2)):
        allow(name, Arg(index, masked_eq, os.O_PATH, 0))
    for cmd in (fcntl.F_GETFD, fcntl.F_GETFL):
        allow("fcntl", Arg(1, eq, cmd))
    allow("ioctl", Arg(1, eq, 0x5451))  # FIOCLEX: Python marks its script close-on-exec.
    allow("prlimit64", Arg(0, eq, 0), Arg(2, eq, 0))
    # Allow local event loops and ordinary pthreads. Force glibc to use
    # clone with visible flags instead of passing a pointer to clone3.
    for name in ("pipe", "pipe2", "epoll_create1", "epoll_ctl", "epoll_wait",
                 "epoll_pwait", "eventfd2", "sched_getaffinity"):
        allow(name)
    clone3 = lib.seccomp_syscall_resolve_name(b"clone3")
    checked(lib.seccomp_rule_add_array(ctx, 0x00050000 | errno.ENOSYS, clone3, 0, None))
    allow("clone", Arg(0, eq, 0x003D0F00))  # glibc pthread_create
    # glibc fork: CHILD_SETTID | CHILD_CLEARTID | SIGCHLD, no CLONE_PARENT.
    allow("clone", Arg(0, eq, 0x01200000 | signal.SIGCHLD))
    checked(lib.seccomp_load(ctx))


def execute(worker, request):
    os.setsid()
    # Fill the private pipe before exec. Never block the supervisor on a
    # worker that refuses to read, even for a maximum-length request.
    reader, writer = os.pipe()
    if fcntl.fcntl(writer, fcntl.F_GETPIPE_SZ) < len(request):
        fcntl.fcntl(writer, fcntl.F_SETPIPE_SZ, len(request))
    if os.write(writer, request) != len(request):
        raise RuntimeError("short request")
    os.dup2(reader, 0)
    os.dup2(os.open(os.devnull, os.O_WRONLY), 2)
    checked(libc.syscall(436, 3, c.c_uint(-1), 0))  # close_range
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    checked(libc.prctl(38, 1, 0, 0, 0))  # PR_SET_NO_NEW_PRIVS
    header = (c.c_uint32 * 2)(0x20080522, 0)  # Linux capability ABI v3
    checked(libc.capset(header, (c.c_uint32 * 6)()))
    # Resolve libseccomp before restricting file opens.
    lib = c.CDLL("libseccomp.so.2")
    landlock(worker)
    seccomp(lib)
    os.execve(worker, [worker], {})


def supervise(worker, request):
    signal.signal(signal.SIGCHLD, signal.SIG_DFL)
    checked(libc.prctl(36, 1, 0, 0, 0))  # PR_SET_CHILD_SUBREAPER
    pid = os.fork()
    if pid == 0:
        try:
            execute(worker, request)
        finally:
            os._exit(127)

    try:
        events = select.poll()
        events.register(0, select.POLLIN)
        events.register(os.pidfd_open(pid), select.POLLIN)
        cancelled = any(fd == 0 for fd, _ in events.poll())
    finally:
        # Pin the leader's PID until signaling is complete. A stop can race
        # setsid, so also target the leader before killing the entire group.
        for target in (pid, -pid):
            try:
                os.kill(target, signal.SIGKILL)
            except ProcessLookupError:
                pass
        _, status = os.waitpid(pid, 0)
        while True:
            try:
                os.waitpid(-1, 0)
            except ChildProcessError:
                break
    return not cancelled and status == 0


def main():
    worker, proof = sys.argv[1:]
    with open("/proc/self/stat", "rb") as info:
        birth = info.read().rsplit(b")", 1)[1].split()[19]
    marker = b" ".join((os.environb[b"PSYCHE_LAUNCH"], str(os.getpid()).encode(), birth))
    os.umask(0o077)
    request = sys.stdin.buffer.readline(LIMIT + 1)
    supported = (sys.platform == "linux" and os.uname().machine == "x86_64"
                 and c.sizeof(c.c_void_p) == 8 and hasattr(os, "pidfd_open"))
    released = (request.endswith(b"\n") and len(request) <= LIMIT
                and not select.select([0], [], [], 0)[0])
    success = supported and released and supervise(worker, request)
    with open(proof, "xb") as out:
        out.write(marker)
        out.flush()
        os.fsync(out.fileno())
    return 0 if success else 1


sys.exit(main())
