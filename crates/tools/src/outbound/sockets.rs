// SPDX-License-Identifier: AGPL-3.0-only
//! Refuse the network sockets of this process and all it starts, for good.
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

const LANDLOCK_CONNECT: u64 = 1 << 1;
const LANDLOCK_NET_PORT: i32 = 2;
#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xc000_003e;
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xc000_00b7;

fn checked(result: libc::c_long) -> io::Result<libc::c_long> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

/// With a port, TCP connections to it stay possible.
pub(super) fn restrict(port: Option<u16>) -> io::Result<()> {
    // SAFETY: plain values. Both later calls need this to work without root.
    checked(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) }.into())?;
    if let Some(port) = port {
        connect_only(port)?;
    }
    let mut filter = filter(port.is_some());
    let program = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    // SAFETY: the program and its instructions live through the call.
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

fn connect_only(port: u16) -> io::Result<()> {
    #[repr(C)]
    struct Ruleset {
        access_fs: u64,
        access_net: u64,
    }
    #[repr(C)]
    struct NetPort {
        allowed_access: u64,
        port: u64,
    }
    let ruleset = Ruleset {
        access_fs: 0,
        access_net: LANDLOCK_CONNECT,
    };
    // An older kernel refuses the size or the unknown right.
    // SAFETY: the kernel reads exactly the initialized structure.
    let fd = checked(unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &raw const ruleset,
            size_of::<Ruleset>(),
            0,
        )
    })
    .map_err(|_| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "an allow list needs Linux 6.7 or newer with Landlock",
        )
    })?;
    // SAFETY: the successful call gave us this descriptor.
    let rules = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    let rule = NetPort {
        allowed_access: LANDLOCK_CONNECT,
        port: port.into(),
    };
    // SAFETY: the descriptor and the rule live through both calls.
    unsafe {
        checked(libc::syscall(
            libc::SYS_landlock_add_rule,
            rules.as_raw_fd(),
            LANDLOCK_NET_PORT,
            &raw const rule,
            0,
        ))?;
        checked(libc::syscall(
            libc::SYS_landlock_restrict_self,
            rules.as_raw_fd(),
            0,
        ))?;
    }
    Ok(())
}

/// Unix and netlink sockets stay. With `tcp`, so do TCP sockets, which
/// Landlock then holds to one port. UDP, raw sockets and other protocols go.
fn filter(tcp: bool) -> Vec<libc::sock_filter> {
    use libc::*;
    const DENY: u32 = SECCOMP_RET_ERRNO | EACCES as u32;
    let op = |code: u32, k: u32, jt, jf| sock_filter {
        code: code as u16,
        jt,
        jf,
        k,
    };
    let load = |offset| op(BPF_LD | BPF_W | BPF_ABS, offset, 0, 0);
    let argument = |n: u32| load(16 + 8 * n);
    let eq = |value, yes, no| op(BPF_JMP | BPF_JEQ | BPF_K, value, yes, no);
    let ret = |action| op(BPF_RET | BPF_K, action, 0, 0);
    let allow = ret(SECCOMP_RET_ALLOW);
    let mut code = vec![
        load(4), // seccomp_data.arch
        eq(ARCH, 1, 0),
        ret(DENY),
        load(0), // seccomp_data.nr
        // The x32 calls of x86-64 have other numbers for the same work.
        op(BPF_JMP | BPF_JGE | BPF_K, 0x4000_0000, 0, 1),
        ret(DENY),
        // Its queue opens sockets without a call. Programs fall back.
        eq(SYS_io_uring_setup as u32, 0, 1),
        ret(SECCOMP_RET_ERRNO | ENOSYS as u32),
    ];
    if tcp {
        for (call, flags) in [(SYS_sendto, 3), (SYS_sendmsg, 2), (SYS_sendmmsg, 3)] {
            code.extend([
                eq(call as u32, 0, 4),
                argument(flags),
                // It sends while connecting, which Landlock does not see.
                op(BPF_JMP | BPF_JSET | BPF_K, MSG_FASTOPEN as u32, 0, 1),
                ret(SECCOMP_RET_ERRNO | EOPNOTSUPP as u32),
                allow,
            ]);
        }
    }
    code.extend([
        eq(SYS_socket as u32, 1, 0),
        allow,
        argument(0),
        eq(AF_UNIX as u32, 1, 0),
        eq(AF_NETLINK as u32, 0, 1),
        allow,
    ]);
    if tcp {
        code.extend([
            eq(AF_INET as u32, 1, 0),
            eq(AF_INET6 as u32, 0, 6),
            argument(1),
            op(BPF_ALU | BPF_AND | BPF_K, 0xf, 0, 0),
            eq(SOCK_STREAM as u32, 0, 3),
            argument(2),
            // Not MPTCP or SCTP, which Landlock does not check.
            eq(0, 2, 0),
            eq(IPPROTO_TCP as u32, 1, 0),
        ]);
        code.push(ret(DENY));
        code.push(allow);
    } else {
        code.push(ret(DENY));
    }
    code
}
