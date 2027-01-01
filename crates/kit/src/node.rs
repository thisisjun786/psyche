// SPDX-License-Identifier: AGPL-3.0-only
//! What this computer is and how busy it is, for its report to the core.
use psys_contract::placement::{Gpu, NodeCapabilities, NodePressure};
use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Read what this computer has. `max_slots` and `tags` are its owner's words.
/// It can start a program to find graphics cards, so call it once at start
/// and not for every report.
///
/// # Errors
/// Fails if the system does not tell its memory.
pub fn capabilities(max_slots: u32, tags: BTreeSet<String>) -> io::Result<NodeCapabilities> {
    let memory_total = system::memory()?.0;
    Ok(NodeCapabilities {
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        cpu_cores: cores(),
        memory_total,
        gpus: system::gpus(memory_total),
        max_slots,
        tags,
    })
}

/// Read how busy this computer is. `place` lies on the disk of the slots.
///
/// # Errors
/// Fails if the system does not tell its load, memory or disk space.
pub fn pressure(
    place: &Path,
    active_slots: u32,
    max_slots: u32,
    draining: bool,
) -> io::Result<NodePressure> {
    let (memory_total, memory_available) = system::memory()?;
    let disk = rustix::fs::statvfs(place)?;
    let percent = system::load()? * 100.0 / f64::from(cores());
    Ok(NodePressure {
        // The cast stops at the limits of the type.
        cpu_percent: percent as u32,
        memory_total,
        memory_available,
        disk_total: disk.f_blocks.saturating_mul(disk.f_frsize),
        disk_available: disk.f_bavail.saturating_mul(disk.f_frsize),
        active_slots,
        max_slots,
        draining,
    })
}

fn cores() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| u32::try_from(n.get()).unwrap_or(u32::MAX))
}

/// What a program of the system prints. `None` if it is missing, fails or
/// hangs, as `nvidia-smi` does with a broken driver.
fn printed(program: &str, args: &[&str]) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let until = Instant::now() + Duration::from_secs(10);
    // These print less than a pipe holds, so they never wait for a reader.
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            Ok(Some(_)) => return None,
            _ => {
                let _ = child.kill();
                std::thread::spawn(move || child.wait());
                return None;
            }
        }
    }
    io::read_to_string(child.stdout.take()?).ok()
}

/// One line for each card: its memory in MiB, then its name.
#[cfg(any(test, not(target_os = "macos")))]
fn nvidia(text: &str) -> Vec<Gpu> {
    text.lines()
        .filter_map(|line| {
            let (memory, name) = line.split_once(',')?;
            Some(Gpu {
                name: name.trim().into(),
                memory: memory.trim().parse::<u64>().ok()? << 20,
                labels: ["cuda".into(), "nvidia".into()].into(),
            })
        })
        .collect()
}

#[cfg(not(target_os = "macos"))]
const NVIDIA: (&str, [&str; 2]) = (
    "nvidia-smi",
    [
        "--query-gpu=memory.total,name",
        "--format=csv,noheader,nounits",
    ],
);

#[cfg(target_os = "macos")]
mod system {
    use super::{Gpu, io, printed};

    fn missing() -> io::Error {
        io::ErrorKind::Unsupported.into()
    }

    /// Total and available bytes.
    pub(super) fn memory() -> io::Result<(u64, u64)> {
        let total = printed("/usr/sbin/sysctl", &["-n", "hw.memsize"])
            .and_then(|text| text.trim().parse().ok())
            .ok_or_else(missing)?;
        let text = printed("/usr/bin/vm_stat", &[]).ok_or_else(missing)?;
        let available = super::vm_stat(&text).ok_or_else(missing)?;
        Ok((total, available.min(total)))
    }

    pub(super) fn load() -> io::Result<f64> {
        printed("/usr/sbin/sysctl", &["-n", "vm.loadavg"])
            .and_then(|text| {
                text.trim_start_matches(['{', ' '])
                    .split(' ')
                    .next()?
                    .replace(',', ".")
                    .parse()
                    .ok()
            })
            .ok_or_else(missing)
    }

    pub(super) fn gpus(memory: u64) -> Vec<Gpu> {
        if cfg!(target_arch = "aarch64") {
            vec![Gpu {
                name: "Apple GPU".into(),
                memory,
                labels: ["apple".into(), "metal".into()].into(),
            }]
        } else {
            Vec::new()
        }
    }
}

/// Free pages and those the system gives back when a program asks.
#[cfg(any(target_os = "macos", test))]
fn vm_stat(text: &str) -> Option<u64> {
    let size: u64 = text
        .split_once("page size of ")?
        .1
        .split(' ')
        .next()?
        .parse()
        .ok()?;
    let pages = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|count| count.trim().trim_end_matches('.').parse::<u64>().ok())
    };
    Some(
        size * (pages("Pages free")?
            + pages("Pages inactive")?
            + pages("Pages speculative").unwrap_or(0)
            + pages("Pages purgeable").unwrap_or(0)),
    )
}

#[cfg(not(target_os = "macos"))]
mod system {
    use super::{Gpu, NVIDIA, io, nvidia, printed};
    use std::fs;

    fn invalid() -> io::Error {
        io::ErrorKind::InvalidData.into()
    }

    /// Total and available bytes.
    pub(super) fn memory() -> io::Result<(u64, u64)> {
        let text = fs::read_to_string("/proc/meminfo")?;
        super::meminfo(&text).ok_or_else(invalid)
    }

    pub(super) fn load() -> io::Result<f64> {
        let text = fs::read_to_string("/proc/loadavg")?;
        let first = text.split(' ').next().ok_or_else(invalid)?;
        first.parse().map_err(|_| invalid())
    }

    pub(super) fn gpus(_: u64) -> Vec<Gpu> {
        let mut gpus = printed(NVIDIA.0, &NVIDIA.1).map_or_else(Vec::new, |text| nvidia(&text));
        gpus.extend(amd());
        gpus
    }

    /// The driver of AMD cards shows their memory as a file.
    fn amd() -> Vec<Gpu> {
        let Ok(cards) = fs::read_dir("/sys/class/drm") else {
            return Vec::new();
        };
        let mut names: Vec<_> = cards.flatten().map(|card| card.path()).collect();
        names.sort();
        let cards = names.iter().filter_map(|card| {
            // Outputs such as `card0-DP-1` lead to the same card.
            let name = card.file_name()?.to_str()?;
            name.strip_prefix("card")?.parse::<u32>().ok()?;
            let device = card.join("device");
            let memory = fs::read_to_string(device.join("mem_info_vram_total")).ok()?;
            let name = fs::read_to_string(device.join("product_name"));
            Some(Gpu {
                name: name.map_or_else(|_| "AMD GPU".into(), |name| name.trim().into()),
                memory: memory.trim().parse().ok()?,
                labels: ["amd".into()].into(),
            })
        });
        cards.collect()
    }
}

#[cfg(any(not(target_os = "macos"), test))]
fn meminfo(text: &str) -> Option<(u64, u64)> {
    let bytes = |name: &str| {
        let line = text.lines().find_map(|line| line.strip_prefix(name))?;
        let count = line.trim_start_matches(':').trim().strip_suffix(" kB")?;
        Some(count.trim().parse::<u64>().ok()? * 1024)
    };
    Some((bytes("MemTotal")?, bytes("MemAvailable")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_computer_describes_itself() {
        let has = capabilities(3, ["office".into()].into()).unwrap();
        assert_eq!(has.os, std::env::consts::OS);
        assert!(has.cpu_cores > 0 && has.memory_total > 1 << 28);
        assert!(has.tags.contains("office"));
        let now = pressure(&std::env::temp_dir(), 1, 3, true).unwrap();
        assert!(now.memory_available <= now.memory_total);
        assert!(now.disk_total > 0 && now.disk_available <= now.disk_total);
        assert_eq!(
            (now.active_slots, now.max_slots, now.draining),
            (1, 3, true)
        );
    }

    #[test]
    fn the_text_of_each_system_is_read_exactly() {
        let linux = "MemTotal:       32000 kB\nMemFree: 1 kB\nMemAvailable:    8000 kB\n";
        assert_eq!(meminfo(linux), Some((32_768_000, 8_192_000)));
        assert_eq!(meminfo("MemTotal: many kB\n"), None);
        let mac = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
                   Pages free:                               10.\n\
                   Pages active:                             99.\n\
                   Pages inactive:                           20.\n\
                   Pages speculative:                         5.\n";
        assert_eq!(vm_stat(mac), Some(35 * 16384));
        let cards = nvidia("24564, NVIDIA GeForce RTX 4090\n[N/A], broken\n");
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].memory, 24564 << 20);
        assert_eq!(cards[0].name, "NVIDIA GeForce RTX 4090");
    }

    #[test]
    fn a_missing_or_failing_program_is_no_card() {
        assert_eq!(printed("/does/not/exist", &[]), None);
        assert_eq!(printed("false", &[]), None);
        assert_eq!(printed("echo", &["card"]).as_deref(), Some("card\n"));
    }
}
