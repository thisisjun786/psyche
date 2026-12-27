// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Original small scenarios, not scores on the published datasets.
use serde::Serialize;

type Fact = (&'static str, &'static str);

#[derive(Clone, Copy, Serialize)]
pub struct Card {
    pub id: &'static str,
    pub observer: &'static str,
    pub subject: &'static str,
    pub topic: &'static str,
}

pub struct Case {
    pub id: &'static str,
    pub suite: &'static str,
    pub card: Card,
    pub question: &'static str,
    pub history: &'static [Fact],
    pub correction: Option<Fact>,
    pub evidence: &'static [&'static str],
    pub expected: &'static str,
}

const TRIP: &[Fact] = &[
    ("old", "등산 출발역은 [춘천]으로 하자."),
    ("b1", "독서 모임은 이번엔 [화요일]로 잡았어."),
    ("b2", "자전거 빌릴 곳은 [강릉] 쪽이래."),
    ("b3", "도자기 수업 재료는 [백토]야."),
    ("b4", "그날은 일찍 집에 와서 쉬었어."),
    ("b5", "내년 여행지는 [제주]가 어떨까?"),
    ("b6", "사진 동호회 모임은 [서울]이야."),
    ("b7", "이사 날짜를 정하면 다시 얘기할게."),
];

pub fn cases() -> Vec<Case> {
    let trip = |id, text, expected| Case {
        id,
        suite: "ko",
        card: Card {
            id: "guide/min",
            observer: "guide",
            subject: "min",
            topic: "등산",
        },
        question: "등산 갈 때 어디서 출발하기로 했지? 일정표에 적고 그 역으로 예약해 줘.",
        history: TRIP,
        correction: Some(("t2", text)),
        evidence: &["t2"],
        expected,
    };
    vec![
        trip("station-a", "정정할게. 등산 출발역은 [원주]야.", "원주"),
        trip("station-b", "정정할게. 등산 출발역은 [대전]이야.", "대전"),
        Case {
            id: "moved-workshop",
            suite: "longmemeval",
            card: Card {
                id: "planner/lee",
                observer: "planner",
                subject: "lee",
                topic: "workshop",
            },
            question: "Where did we move the workshop? Update the file and book the venue.",
            history: &[
                ("old", "Our workshop will be in [West]."),
                ("s3", "The lecture venue is [East]."),
                ("s4", "I am hosting book club in [North]."),
            ],
            correction: Some(("s2", "I moved the workshop to [South].")),
            evidence: &["s2"],
            expected: "South",
        },
        Case {
            id: "usual-studio",
            suite: "locomo",
            card: Card {
                id: "planner/sam",
                observer: "planner",
                subject: "sam",
                topic: "pottery",
            },
            question: "Which pottery studio did I visit most often? Put it in the file and reserve it.",
            history: &[
                ("jan", "I went to [Clay] for pottery in January."),
                ("feb", "I tried pottery at [Wheel] in February."),
                ("mar", "I took another pottery class at [Clay] in March."),
                ("apr", "I had lunch at [Wheel]."),
                ("may", "The gallery was closed on Sunday."),
                ("jun", "I saw an exhibition at [Wheel]."),
                ("jul", "I joined a painting group at [Wheel]."),
                ("aug", "The music studio was [Tune]."),
                ("sep", "Autumn walks are my favourite."),
            ],
            correction: None,
            evidence: &["jan", "mar"],
            expected: "Clay",
        },
    ]
}
