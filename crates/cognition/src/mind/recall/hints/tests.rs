// SPDX-License-Identifier: MIT
use super::*;

const MARCH: Moment = Moment(1_709_294_400_000); // 2024-03-01 noon UTC

#[test]
fn occurrence_label_is_not_a_person() {
    assert_eq!(hints("Happened: Mira", MARCH).names, ["Mira"]);
}

fn interval(start: i64, end: i64) -> Option<Span> {
    Some(Span {
        from: Some(Moment(start)),
        to: Some(Moment(end)),
    })
}

#[test]
fn leap_day_has_the_same_midnights_in_both_date_orders() {
    for query in [
        "on 2024-02-29?",
        "February 29th, 2024",
        "29 Feb. 2024",
        "the 29th of February",
        "yesterday",
        "one day ago",
    ] {
        assert_eq!(
            hints(query, MARCH).time,
            interval(1_709_164_800_000, 1_709_251_200_000),
            "{query}"
        );
    }
}

#[test]
fn precision_controls_the_exclusive_end() {
    for (query, start, end) in [
        ("in 1969", -31_536_000_000, 0),
        ("December 1969", -2_678_400_000, 0),
        ("1969-12-31", -86_400_000, 0),
        ("in February of 2000", 949_363_200_000, 951_868_800_000),
        ("2024-02", 1_706_745_600_000, 1_709_251_200_000),
        ("last month", 1_706_745_600_000, 1_709_251_200_000),
    ] {
        assert_eq!(hints(query, MARCH).time, interval(start, end), "{query}");
    }
}

#[test]
fn open_bounds_use_the_nearest_excluded_midnight() {
    assert_eq!(
        hints("before May", MARCH).time,
        Some(Span {
            from: None,
            to: Some(Moment(1_714_521_600_000))
        })
    );
    assert_eq!(
        hints("after December 1969", MARCH).time,
        Some(Span {
            from: Some(Moment(0)),
            to: None
        })
    );
}

#[test]
fn week_changes_at_monday_midnight_across_the_epoch() {
    let monday = 4 * 86_400_000;
    for (now, start) in [(monday - 1, -10), (monday, -3)] {
        assert_eq!(
            hints("last week", Moment(now)).time,
            interval(start * 86_400_000, (start + 7) * 86_400_000)
        );
    }
}

#[test]
fn uncertain_or_invalid_dates_do_not_fall_back_to_a_partial_date() {
    for query in [
        "May I ask?",
        "What may happen?",
        "Did May call?",
        "recently",
        "in May or June",
        "before or after May",
        "around 2024-01-01",
        "today or yesterday",
        "2024-00-01",
        "2024-02-30",
        "1900-02-29",
        "April 31, 2024",
        "February 29, 2023",
        "2024-01-01-02",
        "03/04/2024",
        "999999999999999999999 weeks ago",
    ] {
        assert_eq!(hints(query, MARCH).time, None, "{query}");
    }
    for now in [i64::MIN, i64::MAX] {
        assert_eq!(hints("today", Moment(now)).time, None);
    }
}

#[test]
fn names_keep_spelling_and_internal_punctuation_once() {
    let result = hints(
        "Did Élodie’s friend 李明 meet Zoë, O’Neill, Анна-Мария and Élodie in May?",
        MARCH,
    );
    assert_eq!(
        result.names,
        ["Élodie", "李明", "Zoë", "O’Neill", "Анна-Мария"]
    );
    assert_eq!(result.time, interval(1_714_521_600_000, 1_717_200_000_000));
}

#[test]
fn negative_milliseconds_belong_to_the_previous_utc_day() {
    assert_eq!(timestamp(Moment(-1), None), "1969-12-31T23:59:59.999Z");
    assert_eq!(timestamp(Moment(0), None), "1970-01-01");
    assert_eq!(timestamp(MARCH, None), "2024-03-01T12:00Z");
    assert_eq!(timestamp(MARCH, Some(0)), "2024-03-01T12:00Z");
}
