use super::*;
use std::cell::Cell;
use std::fmt::Write as _;
use std::time::Instant;

thread_local! { static SCANS: Cell<usize> = const { Cell::new(0) }; }

pub(super) fn scan() {
    SCANS.set(SCANS.get() + 1);
}

fn random(seed: &mut u64) -> usize {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed as usize
}

#[test]
fn shared_prefix_budget_refuses_before_publication() {
    let folder = super::tests::Tree::new();
    let path = folder.path("collision");
    let text = "a".repeat(64 * 1024);
    let patterns: Vec<_> = (0..64).map(|i| format!("{}{i}", "a".repeat(300))).collect();
    let edits: Vec<_> = patterns
        .iter()
        .map(|s| (s.as_str(), "replacement"))
        .collect();
    std::fs::write(&path, &text).unwrap();
    assert!(edit(&path, &edits).unwrap_err().contains("smaller batches"));
    assert_eq!(std::fs::read_to_string(path).unwrap(), text);
}

#[test]
fn review_batch_scans_the_eight_mib_input_once() {
    let mut seed = 0x9e3779b97f4a7c15;
    let mut text = String::with_capacity(MAX_BYTES);
    while text.len() < MAX_BYTES - 16 {
        write!(&mut text, "{:016x}", random(&mut seed)).unwrap();
    }
    let mut ranges: Vec<_> = (0..2700)
        .map(|i| (usize::MAX, &text[i * 2900..(i + 1) * 2900], ""))
        .collect();
    SCANS.set(0);
    let start = Instant::now();
    locate(&text, &mut ranges, Deadline::new()).unwrap();
    println!(
        "{} bytes, 2700 replacements, {} long scans, {:?}",
        text.len(),
        SCANS.get(),
        start.elapsed()
    );
    ranges.sort_unstable_by_key(|r| r.0);
    for (i, range) in ranges.iter().enumerate() {
        assert_eq!(range.0, i * 2900);
    }
    assert_eq!(SCANS.get(), 1);
}

fn compare(text: &str, words: &[&str]) {
    let mut actual: Vec<_> = words
        .iter()
        .map(|&w| (usize::MAX, w, "replacement"))
        .collect();
    let mut expected = actual.clone();
    let old = reference(text, &mut expected).map_err(|e| e.to_string());
    let new = locate(text, &mut actual, Deadline::new()).map_err(|e| e.to_string());
    assert_eq!(new, old);
    if old.is_ok() {
        expected.sort_unstable();
        actual.sort_unstable();
        assert_eq!(actual, expected);
    }
}

#[test]
fn matches_previous_locations_and_errors_on_random_batches() {
    let mut seed = 0x9321ad55fba87111;
    for case in 0..512 {
        let mut text = String::new();
        for _ in 0..320 {
            write!(&mut text, "{:016x}", random(&mut seed)).unwrap();
        }
        let count = if case % 2 == 0 {
            40
        } else {
            1 + random(&mut seed) % 32
        };
        let mut words: Vec<_> = (0..count)
            .map(|i| {
                let at = i * 120 + random(&mut seed) % 8;
                let len = if case % 3 == 0 {
                    4 + random(&mut seed) % 100
                } else {
                    80 + random(&mut seed) % 30
                };
                &text[at..at + len]
            })
            .collect();
        match case % 5 {
            0 => words.push("missing"),
            1 => words.push(words[0]),
            2 => words.push(&text[10..100]),
            3 => words.push(&words[0][..words[0].len() - 1]),
            _ => {}
        }
        compare(&text, &words);
    }
    for _ in 0..512 {
        let text: String = (0..96)
            .map(|_| ['a', 'b', '🍊', 'é'][random(&mut seed) % 4])
            .collect();
        let chars: Vec<_> = text
            .char_indices()
            .map(|(i, _)| i)
            .chain([text.len()])
            .collect();
        let words: Vec<_> = (0..1 + random(&mut seed) % 48)
            .map(|_| {
                let at = random(&mut seed) % 90;
                &text[chars[at]..chars[at + 1 + random(&mut seed) % 6]]
            })
            .collect();
        compare(&text, &words);
    }
    compare("aaaa", &["aaa"]);
    compare("é🍊abc", &["é🍊", "🍊a"]);
}

// Frozen pre-change matcher from ac348d39f. Keep the reference out of the worker.
fn reference(original: &str, ranges: &mut [(usize, &str, &str)]) -> io::Result<()> {
    let threshold = original.len().isqrt();
    ranges.sort_unstable_by_key(|&(_, old, _)| old.len());
    let split = if ranges.len() <= 32 {
        0
    } else {
        ranges.partition_point(|&(_, old, _)| old.len() <= threshold)
    };
    let (short, long) = ranges.split_at_mut(split);
    for (position, old, _) in long {
        let start = original.find(*old).ok_or_else(|| invalid("no match"))?;
        // Start one character later to detect overlapping occurrences too.
        let next = start + old.chars().next().unwrap().len_utf8();
        if original[next..].contains(*old) {
            return Err(invalid("match is not unique"));
        }
        *position = start;
    }
    if !short.is_empty() {
        short.sort_unstable_by(|a, b| a.1.cmp(b.1));
        if short
            .windows(2)
            .any(|pair| pair[1].1.starts_with(pair[0].1))
        {
            return Err(invalid("edits overlap or match is not unique"));
        }
        for (start, _) in original.char_indices() {
            let suffix = &original[start..];
            let index = short.partition_point(|&(_, old, _)| old <= suffix);
            if index != 0 && suffix.starts_with(short[index - 1].1) {
                let position = &mut short[index - 1].0;
                if *position != usize::MAX {
                    return Err(invalid("match is not unique"));
                }
                *position = start;
            }
        }
        if short.iter().any(|range| range.0 == usize::MAX) {
            return Err(invalid("no match"));
        }
    }
    Ok(())
}
