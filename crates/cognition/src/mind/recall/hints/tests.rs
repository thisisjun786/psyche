// SPDX-License-Identifier: AGPL-3.0-only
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

/// Midnight at the start of a date.
fn date(year: i64, month: i64, day: i64) -> Moment {
    calendar::Date::period(year, Some(month), Some(day))
        .and_then(|span| span.from)
        .unwrap()
}

type Ymd = (i64, i64, i64);

/// Each case has the inclusive first day and exclusive last day.
fn expect(now: Moment, cases: &[(&str, Ymd, Ymd)]) {
    for (query, from, to) in cases {
        let want = Some(Span {
            from: Some(date(from.0, from.1, from.2)),
            to: Some(date(to.0, to.1, to.2)),
        });
        assert_eq!(hints(query, now).time, want, "{query}");
    }
}

// MARCH is a Friday. The previous day is a leap day.
#[test]
fn english_counts_may_be_words() {
    expect(
        MARCH,
        &[
            ("4 weeks ago", (2024, 1, 29), (2024, 2, 5)),
            (
                "What did I say four weeks ago?",
                (2024, 1, 29),
                (2024, 2, 5),
            ),
            ("Three days ago I ran", (2024, 2, 27), (2024, 2, 28)),
            ("two months ago", (2024, 1, 1), (2024, 2, 1)),
            ("twelve months ago", (2023, 3, 1), (2023, 4, 1)),
            ("twenty-five days ago", (2024, 2, 5), (2024, 2, 6)),
            ("twenty five days ago", (2024, 2, 5), (2024, 2, 6)),
            ("the red one two days ago", (2024, 2, 28), (2024, 2, 29)),
            ("the day before yesterday", (2024, 2, 28), (2024, 2, 29)),
            ("Tell me about last month", (2024, 2, 1), (2024, 3, 1)),
            (
                "What did I eat last week before lunch?",
                (2024, 2, 19),
                (2024, 2, 26),
            ),
            ("last year", (2023, 1, 1), (2024, 1, 1)),
        ],
    );
}

#[test]
fn a_counted_window_runs_through_today() {
    expect(
        MARCH,
        &[
            ("past two months", (2024, 1, 1), (2024, 3, 2)),
            ("in the past two weeks", (2024, 2, 16), (2024, 3, 2)),
            ("over the last three months", (2023, 12, 1), (2024, 3, 2)),
            ("What about the last 10 days?", (2024, 2, 20), (2024, 3, 2)),
            ("over these last two weeks", (2024, 2, 16), (2024, 3, 2)),
            ("during the past week", (2024, 2, 23), (2024, 3, 2)),
            ("최근 두 달", (2024, 1, 1), (2024, 3, 2)),
            ("최근 3주간 뭐 했지?", (2024, 2, 9), (2024, 3, 2)),
            ("최근 3주 하루 평균", (2024, 2, 9), (2024, 3, 2)),
            ("지난 세 달 동안", (2023, 12, 1), (2024, 3, 2)),
            ("지난 3일 동안", (2024, 2, 27), (2024, 3, 2)),
            ("최근 일주일", (2024, 2, 23), (2024, 3, 2)),
            ("지난 1년간", (2023, 3, 1), (2024, 3, 2)),
        ],
    );
}

#[test]
fn a_last_weekday_is_the_latest_one_before_today() {
    expect(
        MARCH,
        &[
            ("last Saturday", (2024, 2, 24), (2024, 2, 25)),
            ("Who came over last Tuesday?", (2024, 2, 27), (2024, 2, 28)),
            ("this past Friday", (2024, 2, 23), (2024, 2, 24)),
            ("last Thursday", (2024, 2, 29), (2024, 3, 1)),
            ("last Saturday, February 24", (2024, 2, 24), (2024, 2, 25)),
            ("지난 토요일", (2024, 2, 24), (2024, 2, 25)),
            ("지난 금요일에", (2024, 2, 23), (2024, 2, 24)),
            // The week is named, so this is not the latest Thursday.
            ("지난주 목요일", (2024, 2, 22), (2024, 2, 23)),
            ("지난 주 일요일에", (2024, 2, 25), (2024, 2, 26)),
        ],
    );
}

#[test]
fn korean_dates_read_with_or_without_spaces_and_particles() {
    expect(
        MARCH,
        &[
            ("어제 뭐 먹었지?", (2024, 2, 29), (2024, 3, 1)),
            ("그제는", (2024, 2, 28), (2024, 2, 29)),
            ("그저께", (2024, 2, 28), (2024, 2, 29)),
            ("지난주에 만난 사람", (2024, 2, 19), (2024, 2, 26)),
            ("지난 주 나 뭐 했어?", (2024, 2, 19), (2024, 2, 26)),
            ("지지난주", (2024, 2, 12), (2024, 2, 19)),
            ("지난달", (2024, 2, 1), (2024, 3, 1)),
            ("저번 달에", (2024, 2, 1), (2024, 3, 1)),
            ("지지난달", (2024, 1, 1), (2024, 2, 1)),
            ("작년", (2023, 1, 1), (2024, 1, 1)),
            ("재작년에", (2022, 1, 1), (2023, 1, 1)),
            ("3일 전", (2024, 2, 27), (2024, 2, 28)),
            ("3 일 전에", (2024, 2, 27), (2024, 2, 28)),
            ("내가 3주 전에 한 말", (2024, 2, 5), (2024, 2, 12)),
            ("친구들이 3일 전에", (2024, 2, 27), (2024, 2, 28)),
            ("Mira가 3일 전에", (2024, 2, 27), (2024, 2, 28)),
            ("한 달 전", (2024, 2, 1), (2024, 3, 1)),
            ("우리 두달전에", (2024, 1, 1), (2024, 2, 1)),
            ("세 달 전", (2023, 12, 1), (2024, 1, 1)),
            ("네 달 전", (2023, 11, 1), (2023, 12, 1)),
            ("열두 달 전", (2023, 3, 1), (2023, 4, 1)),
            ("6개월 전", (2023, 9, 1), (2023, 10, 1)),
            ("이틀 전", (2024, 2, 28), (2024, 2, 29)),
            ("일주일 전", (2024, 2, 19), (2024, 2, 26)),
            ("2년 전", (2022, 1, 1), (2023, 1, 1)),
        ],
    );
}

#[test]
fn windows_and_offsets_cross_month_leap_and_year_ends() {
    expect(
        date(2024, 3, 31),
        &[
            ("the past month", (2024, 2, 29), (2024, 4, 1)),
            ("the last one month", (2024, 2, 29), (2024, 4, 1)),
            ("one month ago", (2024, 2, 1), (2024, 3, 1)),
        ],
    );
    expect(
        date(2023, 3, 31),
        &[("최근 한 달", (2023, 2, 28), (2023, 4, 1))],
    );
    expect(
        date(2024, 2, 29),
        &[("the past year", (2023, 2, 28), (2024, 3, 1))],
    );
    // A Monday.
    expect(
        date(2024, 1, 1),
        &[
            ("yesterday", (2023, 12, 31), (2024, 1, 1)),
            ("그제", (2023, 12, 30), (2023, 12, 31)),
            ("last Monday", (2023, 12, 25), (2023, 12, 26)),
            ("last Sunday", (2023, 12, 31), (2024, 1, 1)),
            ("지난달", (2023, 12, 1), (2024, 1, 1)),
            ("두 달 전", (2023, 11, 1), (2023, 12, 1)),
            ("the past two months", (2023, 11, 1), (2024, 1, 2)),
        ],
    );
}

#[test]
fn relative_dates_use_local_midnight() {
    // 23:30 UTC on Thursday is already Friday in Seoul.
    let now = Moment(date(2024, 2, 29).0 + 84_600_000);
    let seoul = Some(540);
    let shift = 540 * 60_000;
    for query in ["어제", "yesterday", "last Thursday", "지난 목요일"] {
        assert_eq!(
            local_hints(query, now, seoul).time,
            interval(date(2024, 2, 29).0 - shift, date(2024, 3, 1).0 - shift),
            "{query}"
        );
    }
}

#[test]
fn relative_dates_can_be_open_bounds() {
    let since = |m| (Some(m), None);
    let until = |m| (None, Some(m));
    for (query, (from, to)) in [
        ("since last Saturday", since(date(2024, 2, 24))),
        ("before the last two weeks", until(date(2024, 2, 16))),
        ("지난주부터", since(date(2024, 2, 19))),
        ("두 달 전부터", since(date(2024, 1, 1))),
        ("작년까지", until(date(2024, 1, 1))),
        ("지난주 이후", since(date(2024, 2, 26))),
        ("지난달 이전에", until(date(2024, 2, 1))),
    ] {
        assert_eq!(hints(query, MARCH).time, Some(Span { from, to }), "{query}");
    }
}

#[test]
fn phrases_that_only_resemble_relative_dates_give_none() {
    for query in [
        // English verbs, prepositions and other nouns.
        "Did the battery last two weeks?",
        "will this last two weeks?",
        "did these last three months?",
        "during the last two weeks before the launch",
        "the last week before the launch",
        "the past month leading up to the launch",
        "출시 전 최근 3주",
        "Can the shop stay open past Friday?",
        "We walked past two months of posters",
        "the last Saturday of the festival",
        "the last two weeks of the trip",
        "the last one I bought",
        "my last meeting",
        "on Saturday",
        "a few weeks ago",
        "the past few weeks",
        "a long time ago",
        "two hours ago",
        // Estimates and parts of a larger amount.
        "two or three weeks ago",
        "two to three weeks ago",
        "between two and three weeks ago",
        "1.5 weeks ago",
        "a hundred and five weeks ago",
        "one year and two months ago",
        "a year two months ago",
        "a year and a half ago",
        "the past month and a half",
        "the last two years and three months",
        "more than two weeks ago",
        "about three weeks ago",
        "zero days ago",
        "last week or last Saturday",
        "not last week",
        "roughly the past two months",
        "approximately the last three weeks",
        "around the past week",
        "almost the last two weeks",
        "everything except the last two weeks",
        "any time other than last week",
        "not the past two months",
        "not this past Friday",
        // Korean words that share syllables with a date.
        "그제야 알았어",
        "그 제안은 뭐였지?",
        "지난 일은 잊자",
        "지난번 회의",
        "지난 몇 달",
        "지난 3월",
        "최근에 산 책",
        "세 주전자",
        "이 일 전에",
        "2020년 전에",
        "세 시간 전",
        // Counted from an event or a date rather than from today.
        "시험 3일 전에 뭐 했지?",
        "휴가 이틀 전",
        "아이 3일 전",
        "가을 두 달 전",
        "집들이 3일 전",
        "결혼식 두 달 전",
        "3월 3일 전에",
        "지난 3일에",
        // Korean estimates, alternatives and longer amounts.
        "약 3주 전",
        "3주 전쯤",
        "3주 전 쯤",
        "두세 달 전",
        "2~3주 전",
        "최근 2~3주 동안",
        "최근 1.5개월",
        "대략 최근 두 달",
        "최근 3주 남짓",
        "최근 두 달 이상",
        "지난주 말고",
        "지난주가 아니라 다른 때",
        "최근 1년 3개월 동안",
        "최근 1년 세 달",
        "최근 한 달 반 동안",
        "지난 두 달 반",
        "한 달 반 전",
        "지난 2~3일 동안",
        "1년 3개월 전",
        "최근 3주 전",
        "어제나 그제",
        "어제 아니면 그제",
        "어제와 그제",
        "99999999999일 전",
    ] {
        assert_eq!(hints(query, MARCH).time, None, "{query}");
    }
}
