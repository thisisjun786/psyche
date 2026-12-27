// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::{fs, io};

pub fn parent(pid: u32) -> Option<u32> {
    parent_from_stat(pid, fs::read_to_string(format!("/proc/{pid}/stat")))
}

pub fn parent_from_stat(pid: u32, stat: io::Result<String>) -> Option<u32> {
    // Linux can return ESRCH on read if the process was reaped after open.
    const ESRCH: i32 = 3;
    let stat = match stat {
        Ok(stat) => stat,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
        Err(e) if e.raw_os_error() == Some(ESRCH) => return None,
        Err(e) => panic!("cannot inspect {pid}: {e}"),
    };
    let mut fields = stat.rsplit_once(") ").unwrap().1.split_whitespace();
    match fields.next().unwrap() {
        "Z" | "X" => None,
        _ => Some(fields.next().unwrap().parse().unwrap()),
    }
}
