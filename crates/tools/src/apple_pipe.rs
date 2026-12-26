//! The worker keeps the read end alive throughout discovery. A descriptor
//! number alone is never evidence, since shells can move or reuse it.
use std::io::{self, PipeReader, Read};
use std::mem::{size_of, size_of_val};
use std::os::fd::AsRawFd;
use std::time::Instant;

use super::{invalid, remaining};

// Darwin's sys/proc_info.h defines pipe_fdinfo but libc only exposes
// vinfo_stat. Keep the fixed-width proc_fileinfo prefix and pipe_info tail.
const PROC_PIDFDPIPEINFO: i32 = 6;
#[repr(C)]
struct PipeInfo {
    file: [u64; 3],
    stat: libc::vinfo_stat,
    endpoints: Endpoints,
    status: i32,
    reserved: i32,
}
const _: () = assert!(size_of::<PipeInfo>() == 184);

#[derive(Clone, Copy, PartialEq)]
#[repr(C)]
pub(super) struct Endpoints {
    handle: u64,
    peer: u64,
}

impl Endpoints {
    fn get(pid: u32, fd: i32) -> io::Result<Self> {
        // SAFETY: the structure consists solely of integer fields.
        let mut info: PipeInfo = unsafe { std::mem::zeroed() };
        let size = size_of::<PipeInfo>() as i32;
        // SAFETY: info is writable for the exact requested byte count.
        let n = unsafe {
            libc::proc_pidfdinfo(
                pid as i32,
                fd,
                PROC_PIDFDPIPEINFO,
                (&raw mut info).cast(),
                size,
            )
        };
        if n != size || info.endpoints.handle == 0 || info.endpoints.peer == 0 {
            return Err(invalid());
        }
        Ok(info.endpoints)
    }

    pub(super) fn writer(reader: &PipeReader) -> io::Result<Self> {
        let pair = Self::get(std::process::id(), reader.as_raw_fd())?;
        Ok(Self {
            handle: pair.peer,
            peer: pair.handle,
        })
    }

    pub(super) fn held_by(self, pid: u32) -> bool {
        any_pipe(pid, |fd| Self::get(pid, fd).is_ok_and(|pair| pair == self)).unwrap_or(false)
    }
}

// Only the worker can read its cleanup pipe to EOF. An external stop
// must leave it alive while it has any pipe beyond the standard streams.
pub(super) fn supervising(pid: u32) -> io::Result<bool> {
    any_pipe(pid, |fd| fd > libc::STDERR_FILENO)
}

fn any_pipe(pid: u32, matches: impl Fn(i32) -> bool) -> io::Result<bool> {
    let mut fds = vec![
        libc::proc_fdinfo {
            proc_fd: -1,
            proc_fdtype: 0
        };
        64
    ];
    loop {
        let Ok(bytes) = i32::try_from(size_of_val(fds.as_slice())) else {
            return Err(invalid());
        };
        // SAFETY: fds contains bytes of writable proc_fdinfo storage.
        let n = unsafe {
            libc::proc_pidinfo(
                pid as i32,
                libc::PROC_PIDLISTFDS,
                0,
                fds.as_mut_ptr().cast(),
                bytes,
            )
        };
        if n <= 0 || n > bytes || n % libc::PROC_PIDLISTFD_SIZE != 0 {
            return Err(super::raced());
        }
        let count = (n / libc::PROC_PIDLISTFD_SIZE) as usize;
        if fds[..count]
            .iter()
            .any(|fd| fd.proc_fdtype == libc::PROX_FDTYPE_PIPE as u32 && matches(fd.proc_fd))
        {
            return Ok(true);
        }
        if n < bytes {
            return Ok(false);
        }
        if fds.len() >= 65536 {
            return Err(invalid());
        }
        fds.resize(fds.len() * 2, fds[0]);
    }
}

pub(super) fn eof(reader: &mut PipeReader, deadline: Instant) -> io::Result<bool> {
    // SAFETY: the worker owns this live descriptor exclusively.
    if unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // A command may have written to the inherited descriptor. Discard
    // those bytes privately. Only a zero-length read confirms closure.
    let mut bytes = [0; 4096];
    loop {
        remaining(deadline)?;
        match reader.read(&mut bytes) {
            Ok(0) => return Ok(true),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}
