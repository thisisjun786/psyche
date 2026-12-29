// SPDX-License-Identifier: AGPL-3.0-only
use super::super::claim::{Moment, Span};

const DAY_MS: i64 = 86_400_000;

// Days before January 1, counting Gregorian leap days through the previous year.
const fn january(year: i64) -> i64 {
    let y = year - 1;
    365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400)
}

const fn months(year: i64) -> [i64; 12] {
    let february = if january(year + 1) - january(year) == 366 {
        29
    } else {
        28
    };
    [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
}

/// UTC reference date for the model to resolve relative expressions.
pub(super) fn date(at: Moment) -> Option<String> {
    let day = at.0.div_euclid(DAY_MS) + january(1970);
    let (mut year, mut end) = (0, 10_000);
    if !(january(year)..january(end)).contains(&day) {
        return None;
    }
    while year + 1 < end {
        let mid = (year + end) / 2;
        if january(mid) <= day {
            year = mid;
        } else {
            end = mid;
        }
    }
    let mut offset = day - january(year);
    for (month, length) in (1..).zip(months(year)) {
        if offset < length {
            return Some(format!("{year:04}-{month:02}-{:02}", offset + 1));
        }
        offset -= length;
    }
    None
}

fn number(field: &str, width: usize) -> Option<i64> {
    (field.len() == width && field.bytes().all(|b| b.is_ascii_digit()))
        .then(|| field.parse().ok())?
}

// First day and day past the named period, in days since the epoch.
fn period(text: &str) -> Option<(i64, i64)> {
    let mut fields = text.split('-');
    let year = number(fields.next()?, 4)?;
    let start = january(year) - january(1970);
    let Some(month) = fields.next() else {
        return Some((start, january(year + 1) - january(1970)));
    };
    let index = usize::try_from(number(month, 2)? - 1).ok()?;
    let lengths = months(year);
    let length = *lengths.get(index)?;
    let start = start + lengths[..index].iter().sum::<i64>();
    let Some(day) = fields.next() else {
        return Some((start, start + length));
    };
    let day = number(day, 2)?;
    if fields.next().is_some() || !(1..=length).contains(&day) {
        return None;
    }
    Some((start + day - 1, start + day))
}

pub(super) fn span(from: Option<&str>, through: Option<&str>) -> Option<Span> {
    let from = match from {
        Some(s) => Some(Moment(period(s)?.0 * DAY_MS)),
        None => None,
    };
    let to = match through {
        Some(s) => Some(Moment(period(s)?.1 * DAY_MS)),
        None => None,
    };
    if matches!((from, to), (Some(a), Some(b)) if a >= b) {
        return None;
    }
    Some(Span { from, to })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_days_floor_before_epoch_and_require_four_digit_years() {
        assert_eq!(date(Moment(-1)).as_deref(), Some("1969-12-31"));
        assert_eq!(date(Moment(0)).as_deref(), Some("1970-01-01"));
        assert_eq!(date(Moment(951_782_400_000)).as_deref(), Some("2000-02-29"));
        assert_eq!(date(Moment(i64::MIN)), None);
        assert_eq!(date(Moment(i64::MAX)), None);
    }

    #[test]
    fn through_includes_the_entire_named_period() {
        for (text, first, past) in [
            ("1969", -31_536_000_000, 0),
            ("2000-02", 949_363_200_000, 951_868_800_000),
            ("2000-02-29", 951_782_400_000, 951_868_800_000),
        ] {
            let held = span(Some(text), Some(text)).unwrap();
            assert_eq!(held.from, Some(Moment(first)));
            assert_eq!(held.to, Some(Moment(past)));
        }
    }

    #[test]
    fn absent_bounds_stay_open() {
        assert_eq!(span(None, None), Some(Span::default()));
        assert_eq!(span(None, Some("1969")).unwrap().from, None);
        assert_eq!(span(Some("1970"), None).unwrap().to, None);
    }

    #[test]
    fn rejects_invalid_dates_and_empty_or_reversed_ranges() {
        for bad in [
            "",
            "+123",
            "2020-1",
            "2020-00",
            "1900-02-29",
            "2024-04-31",
            "2024-01-01-",
        ] {
            assert_eq!(span(Some(bad), None), None);
            assert_eq!(span(None, Some(bad)), None);
        }
        assert_eq!(span(Some("2024-03-01"), Some("2024-02")), None);
        assert_eq!(span(Some("2025"), Some("2023")), None);
    }
}
