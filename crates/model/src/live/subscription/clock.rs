// SPDX-License-Identifier: AGPL-3.0-only
//! Reset times as text. Milliseconds since 1970, by Howard Hinnant's calendar
//! algorithms.
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |time| {
        u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
    })
}

/// UTC in the form JavaScript writes, to the second.
pub(super) fn utc(at: u64) -> String {
    let (days, time) = (at / 86_400_000, at / 1000 % 86400);
    let day = days + 719_468;
    let (era, doe) = (day / 146_097, day % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let shifted = (5 * doy + 2) / 153;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{:02}T{:02}:{:02}:{:02}.000Z",
        doy - (153 * shifted + 2) / 5 + 1,
        time / 3600,
        time / 60 % 60,
        time % 60
    )
}

/// Read an RFC 3339 time. Fractions of a second are dropped.
pub(super) fn parse(text: &str) -> Option<u64> {
    let part = |from: usize, to: usize| -> Option<i64> {
        let digits = text.get(from..to)?;
        let plain = digits.bytes().all(|b| b.is_ascii_digit());
        plain.then(|| digits.parse().ok())?
    };
    let bytes = text.as_bytes();
    let marks = [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')];
    if marks.iter().any(|&(at, mark)| bytes.get(at) != Some(&mark)) {
        return None;
    }
    let (year, month, day) = (part(0, 4)?, part(5, 7)?, part(8, 10)?);
    let (hour, minute, second) = (part(11, 13)?, part(14, 16)?, part(17, 19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
        return None;
    }
    let zone = text
        .get(19..)?
        .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let east = match zone.as_bytes() {
        b"Z" => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let at = text.len() - 5;
            let minutes = part(at, at + 2)? * 60 + part(at + 3, at + 5)?;
            if *sign == b'+' { minutes } else { -minutes }
        }
        _ => return None,
    };
    let year = year - i64::from(month <= 2);
    let (era, yoe) = (year.div_euclid(400), year.rem_euclid(400));
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let seconds = days * 86400 + (hour * 60 + minute - east) * 60 + second;
    u64::try_from(seconds).ok()?.checked_mul(1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_survive_a_round_trip_and_offsets_apply() {
        for (text, seconds) in [
            ("1970-01-01T00:00:00.000Z", 0),
            ("2000-02-29T23:59:59.000Z", 951_868_799),
            ("2026-12-28T08:52:46.000Z", 1_798_447_966),
            ("2100-03-01T00:00:00.000Z", 4_107_542_400),
        ] {
            assert_eq!(parse(text), Some(seconds * 1000), "{text}");
            assert_eq!(utc(seconds * 1000), text);
        }
        let zero = parse("2100-01-01T00:00:00.123456+00:00");
        assert_eq!(zero, Some(4_102_444_800_000));
        assert_eq!(parse("2100-01-01T09:00:00+09:00"), zero);
        assert_eq!(parse("2099-12-31T19:00:00-05:00"), zero);
        for bad in [
            "",
            "soon",
            "2100-13-01T00:00:00Z",
            "2100-01-01T00:00:00",
            "2100-01-01",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }
}
