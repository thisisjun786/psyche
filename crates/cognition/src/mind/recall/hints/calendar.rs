// SPDX-License-Identifier: AGPL-3.0-only
//! Gregorian calendar arithmetic in UTC. Only convert to milliseconds at the edges.
use super::{Moment, Span};

const DAY: i64 = 86_400_000;

fn january(year: i64) -> i64 {
    let y = year - 1;
    365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) - 719_162
}

fn length(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn span(start: i64, end: i64) -> Option<Span> {
    Some(Span {
        from: Some(Moment(start.checked_mul(DAY)?)),
        to: Some(Moment(end.checked_mul(DAY)?)),
    })
}

pub(super) struct Date {
    pub year: i64,
    pub month: i64,
    day: i64,
    days: i64,
}

impl Date {
    pub fn at(moment: Moment) -> Self {
        let days = moment.0.div_euclid(DAY);
        // Each 400-year cycle has 146097 days. Correct for the position
        // of leap days within the estimated year.
        let mut year = 1970 + (days * 400).div_euclid(146_097);
        if january(year) > days {
            year -= 1;
        } else if january(year + 1) <= days {
            year += 1;
        }
        let mut day = days - january(year) + 1;
        let mut month = 1;
        while day > length(year, month) {
            day -= length(year, month);
            month += 1;
        }
        Self {
            year,
            month,
            day,
            days,
        }
    }

    pub fn period(year: i64, month: Option<i64>, day: Option<i64>) -> Option<Span> {
        let Some(month) = month else {
            return span(january(year), january(year + 1));
        };
        if !(1..=12).contains(&month) {
            return None;
        }
        let start = january(year) + (1..month).map(|m| length(year, m)).sum::<i64>();
        let count = length(year, month);
        match day {
            Some(d) if (1..=count).contains(&d) => span(start + d - 1, start + d),
            Some(_) => None,
            None => span(start, start + count),
        }
    }

    pub fn relative(&self, unit: &str, offset: i32) -> Option<Span> {
        let n = i64::from(offset);
        match unit {
            "day" => span(self.days + n, self.days + n + 1),
            "week" => {
                // 1970-01-01 was Thursday.
                let monday = self.days - (self.days + 3).rem_euclid(7) + n * 7;
                span(monday, monday + 7)
            }
            "month" => {
                let index = self.month - 1 + n;
                Self::period(
                    self.year + index.div_euclid(12),
                    Some(index.rem_euclid(12) + 1),
                    None,
                )
            }
            "year" => Self::period(self.year + n, None, None),
            _ => None,
        }
    }

    /// The given number of units up to and including today. A month without
    /// this day of the month starts the interval on its last day.
    pub fn recent(&self, unit: &str, count: i32) -> Option<Span> {
        let n = i64::from(count);
        let months = match unit {
            "day" => return span(self.days - n, self.days + 1),
            "week" => return span(self.days - 7 * n, self.days + 1),
            "month" => n,
            "year" => 12 * n,
            _ => return None,
        };
        let index = self.month - 1 - months;
        let year = self.year + index.div_euclid(12);
        let month = index.rem_euclid(12) + 1;
        let day = self.day.min(length(year, month));
        Some(Span {
            from: Self::period(year, Some(month), Some(day))?.from,
            to: span(self.days, self.days + 1)?.to,
        })
    }

    /// The latest such weekday before today. Monday is 0.
    pub fn last_weekday(&self, weekday: i64) -> Option<Span> {
        let back = (self.days + 3 - weekday - 1).rem_euclid(7) + 1;
        span(self.days - back, self.days - back + 1)
    }

    /// A weekday of the calendar week `offset` weeks away. Monday is 0.
    pub fn weekday_of(&self, offset: i32, weekday: i64) -> Option<Span> {
        let monday = self.days - (self.days + 3).rem_euclid(7);
        let day = monday + 7 * i64::from(offset) + weekday;
        span(day, day + 1)
    }
}

// The exclusive upper bound limits when an event could have happened.
// It says nothing about how long the consequences lasted.
pub(in crate::mind::recall) fn occurrence(span: Span, offset: Option<i32>) -> Option<String> {
    let span = span.local(offset);
    let (start, end) = match (span.from, span.to) {
        (Some(start), Some(end)) if start < end => (start, end),
        (Some(start), None) => return Some(format!("on or after {}", render(start, offset))),
        (None, Some(end)) => return Some(format!("before {}", render(end, offset))),
        _ => return None,
    };
    let first = Date::at(start);
    let last = Date::at(Moment(end.0 - 1));
    let date = |d: &Date| format!("{:04}-{:02}-{:02}", d.year, d.month, d.day);
    Some(if first.days == last.days {
        date(&first)
    } else if Date::period(first.year, None, None) == Some(span) {
        format!("{:04}", first.year)
    } else if Date::period(first.year, Some(first.month), None) == Some(span) {
        format!("{:04}-{:02}", first.year, first.month)
    } else {
        format!("{} to {}", date(&first), date(&last))
    })
}

pub(super) fn render(moment: Moment, offset: Option<i32>) -> String {
    let Date {
        year, month, day, ..
    } = Date::at(moment);
    let ms = moment.0.rem_euclid(DAY);
    let seconds = ms / 1000;
    let date = format!("{year:04}-{month:02}-{day:02}");
    let minutes = offset.unwrap_or_default();
    if ms == 0 && minutes == 0 {
        return date;
    }
    let zone = if minutes == 0 {
        "Z".into()
    } else {
        crate::mind::claim::offset_suffix(minutes)
    };
    let time = format!("{date}T{:02}:{:02}", seconds / 3600, seconds / 60 % 60);
    match (seconds % 60, ms % 1000) {
        (0, 0) => format!("{time}{zone}"),
        (s, 0) => format!("{time}:{s:02}{zone}"),
        (s, fraction) => format!("{time}:{s:02}.{fraction:03}{zone}"),
    }
}
