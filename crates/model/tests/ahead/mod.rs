// SPDX-License-Identifier: AGPL-3.0-only
//! A reset time that a provider could report.
use std::{
    sync::LazyLock,
    time::{SystemTime, UNIX_EPOCH},
};

/// Midnight UTC three days ahead, in seconds. A reset that no subscription
/// window can reach would not be believed.
pub static RESET: LazyLock<u64> = LazyLock::new(|| {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    (now.as_secs() / 86400 + 3) * 86400
});

/// The UTC date of a time in seconds, as `2027-01-04`.
pub fn date(seconds: u64) -> String {
    let (mut year, mut day) = (1970, seconds / 86400);
    let leap = |year: u64| {
        year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
    };
    while day >= 365 + u64::from(leap(year)) {
        day -= 365 + u64::from(leap(year));
        year += 1;
    }
    let february = 28 + u64::from(leap(year));
    let mut month = 1;
    for length in [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30] {
        if day < length {
            break;
        }
        day -= length;
        month += 1;
    }
    format!("{year:04}-{month:02}-{:02}", day + 1)
}
