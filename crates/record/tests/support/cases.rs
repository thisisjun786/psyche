// SPDX-License-Identifier: AGPL-3.0-only
//! Many generated inputs for one property, from fixed seeds and without a
//! dependency. A failure is reduced to a small input before it is reported.
use std::panic::{AssertUnwindSafe, catch_unwind};

/// Every choice that made one input. Shorter and lower choices make a simpler
/// one, so reducing the tape reduces whatever was made from it.
pub struct Source {
    tape: Vec<u32>,
    at: usize,
    /// `None` repeats the tape, and takes the first choice after its end.
    state: Option<u64>,
}

impl Source {
    /// A number below `n`.
    pub fn pick(&mut self, n: usize) -> usize {
        let value = match (self.tape.get(self.at), &mut self.state) {
            (Some(&value), _) => value,
            (None, None) => 0,
            (None, Some(state)) => {
                // SplitMix64, so that neighbouring seeds share nothing.
                *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let mut z = *state;
                z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                let value = ((z ^ (z >> 31)) >> 32) as u32;
                self.tape.push(value);
                value
            }
        };
        self.at += 1;
        value as usize % n
    }

    #[allow(dead_code, reason = "not every test file picks text")]
    pub fn one<T: Copy>(&mut self, of: &[T]) -> T {
        of[self.pick(of.len())]
    }

    /// Up to `most` of these pieces, one after another.
    #[allow(dead_code, reason = "not every test file picks text")]
    pub fn text(&mut self, pieces: &[&str], most: usize) -> String {
        (0..self.pick(most + 1)).map(|_| self.one(pieces)).collect()
    }
}

fn fails(
    tape: Vec<u32>,
    state: Option<u64>,
    property: &impl Fn(&mut Source),
) -> Option<(Vec<u32>, String)> {
    let mut source = Source { tape, at: 0, state };
    let end = catch_unwind(AssertUnwindSafe(|| property(&mut source)));
    source.tape.truncate(source.at);
    let cause = end.err()?;
    let text = cause.downcast_ref::<String>().cloned();
    let text = text.or_else(|| cause.downcast_ref::<&str>().map(|s| (*s).to_owned()));
    Some((source.tape, text.unwrap_or_default()))
}

/// Run `property` on `count` inputs. It panics where it does not hold.
pub fn check(count: u64, property: impl Fn(&mut Source)) {
    for seed in 0..count {
        let Some(mut worst) = fails(vec![], Some(seed), &property) else {
            continue;
        };
        let mut left = (count * 10).min(2_000);
        let mut smaller = true;
        while std::mem::take(&mut smaller) {
            let mut size = worst.0.len();
            while size > 0 {
                let mut at = 0;
                while at + size <= worst.0.len() && left > 0 {
                    let mut without = worst.0.clone();
                    without.drain(at..at + size);
                    left -= 1;
                    match fails(without, None, &property) {
                        Some(found) if found.0.len() < worst.0.len() => {
                            worst = found;
                            smaller = true;
                        }
                        _ => at += size,
                    }
                }
                size /= 2;
            }
            for at in 0..worst.0.len() {
                for value in [0, 1, 2, 3, 5, 8] {
                    if left == 0 || worst.0.get(at).is_none_or(|&old| old <= value) {
                        break;
                    }
                    let mut lower = worst.0.clone();
                    lower[at] = value;
                    left -= 1;
                    if let Some(found) = fails(lower, None, &property) {
                        worst = found;
                        smaller = true;
                        break;
                    }
                }
            }
        }
        panic!("seed {seed}, choices {:?}\n{}", worst.0, worst.1);
    }
}
