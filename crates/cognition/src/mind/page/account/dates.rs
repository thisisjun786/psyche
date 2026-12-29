// SPDX-License-Identifier: AGPL-3.0-only
use super::super::{Claim, Kind, Moment};

const DAY: i64 = 86_400_000;

// March starts the arithmetic year so leap day comes last.
fn civil(at: Moment) -> (i64, i64, i64) {
    let days = at.0.div_euclid(DAY) + 719_468;
    let era = days.div_euclid(146_097);
    let day = days.rem_euclid(146_097);
    let year = (day - day / 1460 + day / 36524 - day / 146096) / 365;
    let ordinal = day - (365 * year + year / 4 - year / 100);
    let month = (5 * ordinal + 2) / 153;
    let d = ordinal - (153 * month + 2) / 5 + 1;
    let m = (month + 2) % 12 + 1;
    let y = 400 * era + year + i64::from(m <= 2);
    (y, m, d)
}

pub(in super::super) fn date(at: Moment) -> String {
    let (y, m, d) = civil(at);
    format!("{y:04}-{m:02}-{d:02}")
}

fn clock(at: Moment, offset: Option<i32>) -> String {
    let ms = at.0.rem_euclid(DAY);
    let mut time = format!("{:02}:{:02}", ms / 3_600_000, ms / 60_000 % 60);
    if ms % 60_000 != 0 {
        time.push_str(&format!(":{:02}", ms / 1000 % 60));
    }
    if ms % 1000 != 0 {
        time.push_str(&format!(".{:03}", ms % 1000));
    }
    if let Some(minutes) = offset.filter(|n| *n != 0) {
        time.push_str(&crate::mind::claim::offset_suffix(minutes));
    }
    time
}

// An event span locates an occurrence. Its exclusive end says nothing
// about the validity of any resulting state.
fn occurrence(from: Moment, to: Moment) -> String {
    let last = Moment(to.0 - 1);
    let (y, m, d) = civil(from);
    let (ly, lm, ld) = civil(last);
    if from.0 % DAY == 0 && to.0 % DAY == 0 && d == 1 && civil(to).2 == 1 && y == ly {
        if m == 1 && lm == 12 {
            return format!("{y:04}");
        }
        if m == lm {
            return format!("{y:04}-{m:02}");
        }
    }
    if (y, m, d) == (ly, lm, ld) {
        date(from)
    } else {
        format!("{} through {}", date(from), date(last))
    }
}

pub(super) fn when(c: &Claim) -> String {
    let held = c.held.local(c.held_offset());
    let said_at = c.said_at.map(|at| at.local(c.utc_offset_min));
    let mut when = match (c.kind, held.from, held.to) {
        (Kind::Event, Some(from), Some(to)) if to > from => occurrence(from, to),
        (Kind::Fact, Some(from), _) => format!("since {}", date(from)),
        (_, Some(from), _) => date(from),
        (_, None, _) => match said_at {
            Some(said) => format!("said {}", date(said)),
            None => format!("learned {}", date(c.learned_at.local(c.utc_offset_min))),
        },
    };
    let report = held.from.zip(said_at).filter(|_| c.held.from != c.said_at);
    if let Some((from, _)) = report
        && from.0.rem_euclid(DAY) != 0
        && (c.kind != Kind::Event || c.held.to.is_none())
    {
        when.push_str(&format!(" {}", clock(from, c.held_offset())));
    }
    if let Some(to) = held.to
        && c.kind != Kind::Event
    {
        when.push_str(&format!(" until {}", date(to)))
    }
    if let Some((from, said)) = report {
        when.push_str(", said");
        let same_day = date(from) == date(said) && c.held.to.is_none();
        if !same_day {
            when.push_str(&format!(" {}", date(said)));
        }
        if same_day || said.0.rem_euclid(DAY) != 0 {
            when.push_str(&format!(" {}", clock(said, c.utc_offset_min)));
        }
    }
    when
}
