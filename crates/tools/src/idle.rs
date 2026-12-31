// SPDX-License-Identifier: AGPL-3.0-only
//! Tell a stuck command from quiet work. Silence alone proves nothing, since a
//! compiler or a download can print nothing for a long time. Only a tree that
//! also computes nothing and only waits for input is stuck.
use std::io;
use std::time::{Duration, Instant};

/// How long a command may show no sign of life at all.
pub(crate) const LIMIT: Duration = Duration::from_secs(300);

/// What a process tree has done so far.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Activity {
    /// Processor time of the whole tree, in clock ticks.
    pub ticks: u64,
    /// Every process with its start time, in order.
    pub tasks: Vec<(u32, u64)>,
    /// Something in it runs or waits for anything but input.
    pub waits: bool,
}

pub(crate) struct Idle {
    pub limit: Duration,
    next: Instant,
    /// The last sample and since when nothing has changed.
    last: Option<(Activity, Instant)>,
}

impl Default for Idle {
    fn default() -> Self {
        Self {
            limit: LIMIT,
            next: Instant::now(),
            last: None,
        }
    }
}

impl Idle {
    /// Whether the command showed no sign of life for the whole limit. A
    /// failed look counts as life, so it never ends a command.
    pub fn stuck(&mut self, quiet: Duration, look: impl FnOnce() -> io::Result<Activity>) -> bool {
        let step = self.limit / 10;
        if quiet < step {
            self.last = None;
            return false;
        }
        let now = Instant::now();
        if now < self.next {
            return false;
        }
        self.next = now + step;
        let Some(seen) = look().ok().filter(|seen| !seen.waits) else {
            self.last = None;
            return false;
        };
        match &self.last {
            Some((before, since)) if *before == seen => {
                now.duration_since(*since) >= self.limit && quiet >= self.limit
            }
            _ => {
                self.last = Some((seen, now));
                false
            }
        }
    }
}

/// Whether the model should hear of the silence when the time limit cuts a
/// command: half a minute, or most of a shorter limit.
pub(crate) fn notable(quiet: Duration, limit: Duration) -> bool {
    let [short, long] = [5, 30].map(Duration::from_secs);
    quiet >= long || quiet >= short && quiet * 2 >= limit
}

pub(crate) fn reason(quiet: Duration) -> String {
    format!(
        "command produced no output for {} s and may be waiting for input",
        quiet.as_secs()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ticks: u64) -> Activity {
        Activity {
            ticks,
            tasks: vec![(7, 1)],
            waits: false,
        }
    }

    /// Look every few milliseconds for a while.
    fn watch(mut look: impl FnMut(u64) -> io::Result<Activity>) -> bool {
        let limit = Duration::from_millis(100);
        let mut idle = Idle {
            limit,
            ..Idle::default()
        };
        let start = Instant::now();
        let mut n = 0;
        while start.elapsed() < limit * 4 {
            n += 1;
            if idle.stuck(start.elapsed(), || look(n)) {
                return start.elapsed() >= limit;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    }

    #[test]
    fn silence_counts_beside_the_limit_it_filled() {
        for (quiet, limit, told) in [
            (1, 1, false),
            (5, 9, true),
            (9, 20, false),
            (29, 120, false),
            (30, 1800, true),
        ] {
            let seconds = Duration::from_secs;
            assert_eq!(
                notable(seconds(quiet), seconds(limit)),
                told,
                "{quiet} {limit}"
            );
        }
    }

    #[test]
    fn only_a_tree_without_any_sign_of_life_is_stuck() {
        assert!(watch(|_| Ok(at(5))));
        assert!(!watch(|n| Ok(at(n))));
        assert!(!watch(|_| Err(io::ErrorKind::PermissionDenied.into())));
        assert!(!watch(|_| Ok(Activity {
            waits: true,
            ..at(5)
        })));
        assert!(!watch(|n| Ok(Activity {
            tasks: vec![(n as u32, 1)],
            ..at(5)
        })));
        // Output in between starts the wait again.
        let mut idle = Idle {
            limit: Duration::from_millis(20),
            ..Idle::default()
        };
        for _ in 0..20 {
            assert!(!idle.stuck(Duration::ZERO, || Ok(at(5))));
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
