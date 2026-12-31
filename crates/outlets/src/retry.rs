// SPDX-License-Identifier: AGPL-3.0-only
//! How long a server asks its callers to stay away.
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// No answer closes a route for longer than this.
const LONGEST: Duration = Duration::from_secs(24 * 60 * 60);

/// The longest wait that any of the usual headers names. `date` reads an HTTP
/// date. Providers send a reset either as a wait or as a time since 1970.
pub fn longest_wait<'a>(
    header: impl Fn(&str) -> Option<&'a str>,
    date: impl Fn(&str) -> Option<SystemTime>,
    now: SystemTime,
) -> Option<Duration> {
    let since = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let waits = [
        ("retry-after-ms", 0.001),
        ("retry-after", 1.0),
        ("x-ratelimit-reset-ms", 0.001),
        ("x-ratelimit-reset", 1.0),
    ];
    waits
        .into_iter()
        .filter_map(|(name, unit)| {
            let value = header(name)?.trim();
            let Ok(count) = value.parse::<f64>() else {
                let until = date(value)?;
                return Some(until.duration_since(now).unwrap_or_default());
            };
            let mut seconds = count * unit;
            // No wait lasts thirty years, so this is a point in time.
            if seconds >= 1e9 {
                seconds -= since.as_secs_f64();
            }
            (seconds.is_finite())
                .then(|| Duration::from_secs_f64(seconds.clamp(0.0, LONGEST.as_secs_f64())))
        })
        .max()
        .map(|wait| wait.min(LONGEST))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_named_wait_counts_in_any_form() {
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let wait = |headers: &[(&str, &'static str)]| {
            let find = |name: &str| {
                let found = headers.iter().find(|(key, _)| *key == name);
                found.map(|(_, value)| *value)
            };
            let date = |text: &str| (text == "soon").then_some(now + Duration::from_secs(9));
            longest_wait(find, date, now).map(|wait| wait.as_millis())
        };
        assert_eq!(wait(&[]), None);
        assert_eq!(wait(&[("retry-after", "never")]), None);
        assert_eq!(wait(&[("retry-after", "NaN")]), None);
        assert_eq!(wait(&[("retry-after", "7")]), Some(7000));
        assert_eq!(wait(&[("retry-after", "soon")]), Some(9000));
        assert_eq!(wait(&[("retry-after-ms", "1500")]), Some(1500));
        assert_eq!(
            wait(&[("retry-after", "2"), ("x-ratelimit-reset-ms", "2500")]),
            Some(2500)
        );
        assert_eq!(
            wait(&[("retry-after", "2"), ("x-ratelimit-reset", "1800000030")]),
            Some(30_000)
        );
        assert_eq!(
            wait(&[("x-ratelimit-reset-ms", "1800000004000")]),
            Some(4000)
        );
        // Neither the past nor a mistake of the server has an effect.
        assert_eq!(wait(&[("x-ratelimit-reset", "1700000000")]), Some(0));
        assert_eq!(wait(&[("retry-after", "-5")]), Some(0));
        assert_eq!(wait(&[("retry-after", "999999999")]), Some(86_400_000));
    }
}
