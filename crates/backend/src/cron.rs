// SPDX-License-Identifier: AGPL-3.0-only
//! Five-field cron in a named time zone. The published parsers build on chrono,
//! which this workspace is leaving (see `deny.toml`), so the few rules are here.
use crate::Error;
use jiff::{
    Timestamp, ToSpan,
    civil::Date,
    tz::{AmbiguousOffset, TimeZone},
};
use std::collections::VecDeque;

pub struct Cron {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    /// Bit 0 is Sunday.
    weekdays: u64,
    any_day: bool,
    any_weekday: bool,
    zone: TimeZone,
}

const EVERY_HOUR: u64 = (1 << 24) - 1;
/// 29 February can be eight years away.
const LONGEST_GAP_DAYS: i32 = 9 * 366;
const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// The values of one field as bits.
fn field(text: &str, low: u32, high: u32, names: &[&str]) -> Option<u64> {
    let value = |text: &str| {
        let named = names.iter().zip(low..);
        let number = match named
            .into_iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(text))
        {
            Some((_, number)) => number,
            None if text.bytes().all(|b| b.is_ascii_digit()) => text.parse().ok()?,
            None => return None,
        };
        (low..=high).contains(&number).then_some(number)
    };
    let mut bits = 0;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, step.parse::<u32>().ok().filter(|s| *s > 0)?),
            None => (part, 1),
        };
        let (from, to) = match range.split_once('-') {
            _ if range == "*" => (low, high),
            Some((from, to)) => (value(from)?, value(to)?),
            // `5/10` means from 5 on.
            None if part.contains('/') => (value(range)?, high),
            None => (value(range)?, value(range)?),
        };
        if from > to {
            return None;
        }
        for number in (from..=to).step_by(step as usize) {
            bits |= 1 << number;
        }
    }
    Some(bits)
}

fn bits(set: u64) -> impl Iterator<Item = i8> {
    (0..64_i8).filter(move |n| set & (1 << n) != 0)
}

impl Cron {
    pub fn parse(expression: &str, zone: &str) -> Result<Self, Error> {
        let wrong = Error::Invalid(
            "a cron expression needs minute, hour, day of month, month and day of week",
        );
        let zone = TimeZone::get(zone).map_err(|_| Error::Invalid("unknown time zone"))?;
        let fields: Vec<_> = expression.split_whitespace().collect();
        let [minutes, hours, days, months, weekdays] = fields[..] else {
            return Err(wrong);
        };
        let read = || {
            let week = field(weekdays, 0, 7, &WEEKDAYS)?;
            Some(Self {
                minutes: field(minutes, 0, 59, &[])?,
                hours: field(hours, 0, 23, &[])?,
                days: field(days, 1, 31, &[])?,
                months: field(months, 1, 12, &MONTHS)?,
                // Sunday is both 0 and 7.
                weekdays: (week | (week >> 7)) & 0x7f,
                any_day: days.starts_with('*'),
                any_weekday: weekdays.starts_with('*'),
                zone,
            })
        };
        read().ok_or(wrong)
    }

    fn on(&self, date: Date) -> bool {
        let day = self.days & (1 << date.day()) != 0;
        let weekday = self.weekdays & (1 << date.weekday().to_sunday_zero_offset()) != 0;
        self.months & (1 << date.month()) != 0
            // Two restricted day fields mean either one, as in every cron.
            && if self.any_day || self.any_weekday { day && weekday } else { day || weekday }
    }

    /// The instants of one local day in order, each once.
    ///
    /// A time that the clocks skip comes as much later as they skipped, and a
    /// time that they repeat comes once. A schedule for every hour follows the
    /// hours that really pass instead.
    fn slots(&self, date: Date) -> Vec<i64> {
        let hourly = self.hours == EVERY_HOUR;
        let mut found = Vec::new();
        for hour in bits(self.hours) {
            for minute in bits(self.minutes) {
                let local = date.at(hour, minute, 0, 0);
                let offsets = match self.zone.to_ambiguous_timestamp(local).offset() {
                    AmbiguousOffset::Unambiguous { offset } => [Some(offset), None],
                    AmbiguousOffset::Gap { .. } if hourly => [None, None],
                    AmbiguousOffset::Gap { before, .. } => [Some(before), None],
                    AmbiguousOffset::Fold { before, after } => {
                        [Some(before), hourly.then_some(after)]
                    }
                };
                let instants = offsets.into_iter().flatten();
                found.extend(
                    instants
                        .filter_map(|o| o.to_timestamp(local).ok())
                        .map(Timestamp::as_millisecond),
                );
            }
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    /// The local days from one before `ms`, whose last times can be shifted past it.
    fn days(&self, ms: i64) -> Result<impl Iterator<Item = Date>, Error> {
        let date = self.zone.to_datetime(instant(ms)?).date();
        let start = date.yesterday().unwrap_or(date);
        Ok((0..LONGEST_GAP_DAYS).map_while(move |n| start.checked_add(n.days()).ok()))
    }

    /// The first slot after `ms`.
    pub fn next(&self, ms: i64) -> Result<Option<i64>, Error> {
        let mut days = self.days(ms)?.filter(|date| self.on(*date));
        Ok(days.find_map(|date| self.slots(date).into_iter().find(|slot| *slot > ms)))
    }

    /// How many slots lie from `first` through `last`, and the latest `keep` of them.
    pub fn between(&self, first: i64, last: i64, keep: usize) -> Result<(u64, Vec<i64>), Error> {
        let end = self.zone.to_datetime(instant(last)?).date();
        let start = self.zone.to_datetime(instant(first)?).date();
        let mut date = start.yesterday().unwrap_or(start);
        let (mut count, mut kept, mut latest) = (0, VecDeque::new(), first - 1);
        while date <= end {
            if self.on(date) {
                for slot in self.slots(date) {
                    if slot > latest && slot <= last {
                        latest = slot;
                        count += 1;
                        kept.push_back(slot);
                        if kept.len() > keep {
                            kept.pop_front();
                        }
                    }
                }
            }
            let Ok(next) = date.tomorrow() else { break };
            date = next;
        }
        Ok((count, kept.into()))
    }
}

fn instant(ms: i64) -> Result<Timestamp, Error> {
    Timestamp::from_millisecond(ms).map_err(|_| Error::Invalid("this time is out of range"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(text: &str) -> i64 {
        text.parse::<Timestamp>().unwrap().as_millisecond()
    }

    fn after(expression: &str, zone: &str, from: &str, count: usize) -> Vec<String> {
        let cron = Cron::parse(expression, zone).unwrap();
        let mut at = ms(from);
        (0..count)
            .map(|_| {
                at = cron.next(at).unwrap().unwrap();
                instant(at).unwrap().to_string()
            })
            .collect()
    }

    #[test]
    fn fields_take_lists_ranges_steps_and_names() {
        // 2027-01-01 is a Friday.
        assert_eq!(
            after(
                "0,30 9-10 * jan mon-fri/2",
                "UTC",
                "2027-01-01T09:30:00Z",
                3
            ),
            [
                "2027-01-01T10:00:00Z",
                "2027-01-01T10:30:00Z",
                "2027-01-04T09:00:00Z"
            ]
        );
        // Two restricted day fields mean either one.
        assert_eq!(
            after("0 0 13 * 5", "UTC", "2027-01-08T00:00:00Z", 2),
            ["2027-01-13T00:00:00Z", "2027-01-15T00:00:00Z"]
        );
        assert_eq!(
            after("0 0 * * 7", "UTC", "2027-01-01T00:00:00Z", 1),
            after("0 0 * * 0", "UTC", "2027-01-01T00:00:00Z", 1)
        );
        assert_eq!(
            after("0 0 29 2 *", "UTC", "2096-03-01T00:00:00Z", 1),
            ["2104-02-29T00:00:00Z"]
        );
        assert_eq!(
            after("50/5 0 * * *", "UTC", "2027-01-01T00:50:00Z", 1),
            ["2027-01-01T00:55:00Z"]
        );
        for wrong in [
            "",
            "* * * *",
            "* * * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 8",
            "5-1 * * * *",
            "*/0 * * * *",
            "+5 * * * *",
            "a * * * *",
            "1, * * * *",
        ] {
            assert!(Cron::parse(wrong, "UTC").is_err(), "{wrong}");
        }
        assert!(Cron::parse("* * * * *", "Mars/Base").is_err());
        let never = Cron::parse("0 0 31 2 *", "UTC").unwrap();
        assert_eq!(never.next(0).unwrap(), None);
    }

    #[test]
    fn a_time_the_clocks_skip_or_repeat_comes_once() {
        // New York skips 02:00 to 03:00 on 14 March and repeats 01:00 to 02:00 on 7 November.
        assert_eq!(
            after("30 2 * * *", "America/New_York", "2027-03-13T12:00:00Z", 2),
            ["2027-03-14T07:30:00Z", "2027-03-15T06:30:00Z"]
        );
        assert_eq!(
            after(
                "30 2,3 * * *",
                "America/New_York",
                "2027-03-13T12:00:00Z",
                2
            ),
            ["2027-03-14T07:30:00Z", "2027-03-15T06:30:00Z"]
        );
        assert_eq!(
            after("30 1 * * *", "America/New_York", "2027-11-06T12:00:00Z", 2),
            ["2027-11-07T05:30:00Z", "2027-11-08T06:30:00Z"]
        );
    }

    #[test]
    fn an_hourly_schedule_follows_the_hours_that_pass() {
        for from in ["2027-03-14T05:00:00Z", "2027-11-07T04:00:00Z"] {
            let slots = after("0 * * * *", "America/New_York", from, 4);
            let all: Vec<_> = slots.iter().map(|slot| ms(slot)).collect();
            assert!(
                all.windows(2).all(|pair| pair[1] - pair[0] == 3_600_000),
                "{slots:?}"
            );
        }
    }

    #[test]
    fn a_range_counts_what_next_would_find() {
        let cron = Cron::parse("*/30 1-3 * * *", "America/New_York").unwrap();
        let (from, to) = (ms("2027-03-10T00:00:00Z"), ms("2027-11-10T00:00:00Z"));
        let (mut at, mut found) = (from - 1, Vec::new());
        while let Some(slot) = cron.next(at).unwrap().filter(|slot| *slot <= to) {
            found.push(slot);
            at = slot;
        }
        let (count, kept) = cron.between(from, to, 3).unwrap();
        assert_eq!(count, found.len() as u64);
        assert_eq!(kept, found[found.len() - 3..]);
    }
}
