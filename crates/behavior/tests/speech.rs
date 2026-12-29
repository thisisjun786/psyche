// SPDX-License-Identifier: MIT
use psyche_behavior::speech::{Intent, correction, intent};

fn all(expected: Intent, texts: &[&str]) {
    let wrong: Vec<_> = texts
        .iter()
        .map(|text| (*text, intent(text)))
        .filter(|(_, found)| *found != expected)
        .collect();
    assert!(wrong.is_empty(), "expected {expected:?}: {wrong:#?}");
}

#[test]
fn korean_requests_to_stop_contact() {
    all(
        Intent::Stop,
        &[
            "연락하지 마",
            "연락하지마",
            "연락하지 말아줘",
            "연락하지 말아 주세요.",
            "당분간 연락하지 마",
            "당분간은 나한테 연락하지 말아줘",
            "이제 먼저 연락하지 마",
            "앞으로 연락 좀 하지 마세요",
            "연락은 하지 말아 줄래?",
            "연락하지 않았으면 좋겠어",
            "연락 안 해도 돼",
            "연락 그만해",
            "그만 좀 연락해",
            "연락 끊어",
            "연락 끊어줘.",
            "먼저 말 걸지 마",
            "말 걸지 마",
            "말걸지마 제발",
            "나한테 말 시키지 마",
            "메시지 보내지 마",
            "톡 그만 보내",
            "안부 보내지 마",
            "안부 묻지 않아도 돼요",
            "알림 보내지 마세요",
            "바쁘니까 연락하지 마",
            "연락하지 마. 할 일이 많아.",
            "연락하지 마 내가 나중에 할게",
        ],
    );
}

#[test]
fn korean_requests_for_quiet() {
    all(
        Intent::Quiet,
        &[
            "방해하지 마",
            "방해하지 말아줘",
            "지금은 방해하지 말아 주세요",
            "회의 중이니까 방해하지 마",
            "방해 금지",
            "방해 안 했으면 좋겠어",
            "조용히 해줘",
            "조용히 좀 해 줘",
            "조용히 있어줘",
            "나 좀 내버려 둬",
            "혼자 있고 싶어",
            "신경 쓰지 마",
            "신경쓰지 마세요",
            "건드리지 마",
            "귀찮게 하지 마",
            "방해하지 말고 조용히 있어",
        ],
    );
}

#[test]
fn korean_words_that_are_not_a_request_about_this_person() {
    all(
        Intent::Unclear,
        &[
            "고객한테 연락하지 마",
            "그 업체에게 메시지 보내지 마",
            "엄마랑 연락하지 마",
            "연락하지 말라고 했어",
            "연락하지 마라는 말을 들었어",
            "\"연락하지 마\"를 영어로 번역해줘",
            "연락하지 말까?",
            "왜 연락하지 않았어?",
            "> 연락하지 마\n이 답장 어떻게 써야 할까? 연락이 고민이야",
            "연락처 정리해줘",
            "안부 전해 줘",
            "방해 요소를 찾아줘",
            "조용히 해 달라는 표지판 문구 만들어줘",
            "조용한 카페 추천해줘",
            "이 버튼은 건드리지 마",
            "그건 신경 쓰지 마",
            "알림 기능 구현해줘",
            "연락하지 마 표지판 만들어줘",
            "그만둘까 고민이야",
        ],
    );
    all(
        Intent::Reply,
        &[
            "고마워, 송장 처리됐어",
            "정말 하지 마",
            "거짓말하지 마",
            "그 파일은 지우지 마",
            "양말 사지 마",
            "계속 말해줘",
        ],
    );
}

#[test]
fn english_requests() {
    all(
        Intent::Stop,
        &[
            "Stop checking in on me.",
            "please don\u{2019}t contact me",
            "Can you stop messaging me?",
            "Don't text me for a while",
            "No more check-ins, please.",
            "I'm busy, stop messaging me",
            "Ok, don't reach out until Monday",
        ],
    );
    all(
        Intent::Quiet,
        &[
            "don't bother me",
            "Do not disturb",
            "Don't disturb me right now.",
            "Leave me alone",
            "Please be quiet",
            "stop interrupting me",
            "I don't want to be disturbed",
        ],
    );
    all(
        Intent::Unclear,
        &[
            "Should I stop checking in?",
            "She wrote \"stop contacting me\" to the bank.",
            "She said, stop messaging me",
            "Did the contact form stop working?",
            "Don't check in the API key",
            "Don't contact the customer yet",
            "Don't bother me with details, just give the total",
            "Write a do not disturb sign",
            "Stop the server",
        ],
    );
    all(
        Intent::Reply,
        &["Thanks, the invoice is paid.", "Don't delete the file"],
    );
}

#[test]
fn pasted_text_does_not_ask_for_quiet() {
    let filler = "The report covers the third quarter in detail. ".repeat(6);
    assert_eq!(
        intent(&format!("{filler}Don't contact me. {filler}")),
        Intent::Unclear
    );
    assert_eq!(
        intent(&format!("{filler}\nDon't contact me.")),
        Intent::Stop
    );
}

#[test]
fn lasting_corrections() {
    for text in [
        "앞으로 가격은 쉼표를 넣어서 써줘",
        "다음부터는 존댓말로 답해줘",
        "이제부터 나를 준이라고 불러줘",
        "아니, 항상 표로 정리해줘",
        "앞으로는 이모지 쓰지 마",
        "앞으로 결과는 짧게 알려줘",
        "매번 출처를 붙여 주세요.",
        "From now on, write prices with commas.",
        "Use metric units from now on",
        "Always answer in Korean",
        "Never use emoji",
        "No, next time put the total first.",
    ] {
        assert!(correction(text), "{text}");
    }
    for text in [
        "가격은 쉼표를 넣어서 써줘",
        "앞으로 3일 날씨 알려줘",
        "앞으로의 계획 정리해줘",
        "앞으로 할 일을 알려줘",
        "앞으로 어떻게 해야 해",
        "앞으로 잘 부탁해?",
        "앞으로 연락하지 마",
        "항상 고마워",
        "\"앞으로 존댓말로 써줘\"를 번역해줘",
        "> 앞으로 존댓말로 써줘\n무슨 뜻이야",
        "Write prices with commas",
        "I always answer in Korean",
        "Never mind",
        "Call me next time",
        "Show me the map next time",
        "Next time show me the map",
        "What happens from now on?",
        "The plan is ready, from now on it is theirs",
        "From now on, don't contact me",
    ] {
        assert!(!correction(text), "{text}");
    }
}
