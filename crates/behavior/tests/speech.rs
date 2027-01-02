// SPDX-License-Identifier: AGPL-3.0-only
use psys_behavior::speech::{Intent, correction, intent};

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
            // Said in other ways.
            "알림 좀 꺼줘",
            "알림 꺼 주세요",
            "이제 알림은 다 꺼줘",
            "알림 좀 꺼줄래?",
            "연락은 이제 그만 주세요",
            "이제 연락 그만 하셔도 돼요",
            "연락 그만 받고 싶어요",
            "연락은 당분간 하지 말아줘",
            "먼저 연락 안 하셨으면 좋겠어요",
            "굳이 연락 안 주셔도 돼요",
            "이제 안부 안 물어봐도 돼",
            "연락하지 말아줬으면 좋겠어",
            "연락하지 말아주셨으면 합니다",
            "말 안 걸었으면 좋겠어",
            // These say when, not to whom.
            "밤에 연락하지 마",
            "주말에는 연락하지 마세요",
            "회의 중에 연락하지 마",
            "밤 11시에 연락하지 마",
            "세시에는 연락하지 마",
            "새벽 두 시에 연락하지 마",
            "밤 11 시 반에는 연락하지 마",
            "오후 열두 시 삼십 분에 연락하지 마",
            "자정에 연락하지 마",
            "아홉 시쯤에 연락하지 마",
            "집에 가는 중이니까 연락하지 마",
            "내 폰에 알림 보내지 마",
            "내 번호에 연락하지 마",
            "자기전에 연락하지 마",
            "다음주에 연락하지 마",
            "내일에는 연락하지 마",
            "회사에 있으니까 연락하지 마",
            "회사에 있을 때 연락하지 마",
            // An unknown word never weakens the request.
            "내 동의 없이 연락하지 마",
            "끊임없이 연락하지 마",
            "갑자기 연락하지 마",
            "이따가 연락하지 마",
            "자다가 깨니까 갑작스레 연락하지 마",
            "네가 먼저 연락하지 마",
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
            "방해 안 하셨으면 좋겠어요",
            "방해하지 말아줬으면 좋겠어",
            "업무에 방해하지 마",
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
            "거래처에 연락하지 마",
            "거래처에는 연락하지 말아줘",
            "거래처에 먼저 연락하지 마세요",
            "거래처에 절대 메시지 보내지 마",
            "그 회사에 연락 안 해도 돼",
            "본사에 연락은 이제 그만해",
            "거래처에 내일 연락하지 마",
            "거래처에 주말에는 연락하지 마",
            "우리 팀에 연락하지 마",
            "친구가 나한테 연락 안 했으면 좋겠어",
            "내가 연락 안 해도 돼",
            "카톡 알림 좀 꺼줘",
            "알림 끄지 마",
            "알림 꺼진 것 같아",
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
fn words_that_only_contain_a_hint_are_ordinary_replies() {
    all(
        Intent::Reply,
        &[
            "알림장 사진 올렸어",
            "알림판에 붙여놨어",
            "그만큼이면 충분해",
            "그만한 이유가 있었어",
            "그 만화 재밌더라",
            "조용필 노래 틀어줘",
            "세 번째 방안부터 해보자",
            "그동안 부산에 있었어",
            "지방 해안을 따라 걸었어",
            "감기를 예방해 주는 차야",
            "양말걸이 하나 샀어",
            "정말 걸어서 갔어",
            "The stopwatch says nine minutes",
            "It was a nonstop flight",
            "We went shopping messily",
            "Please leave meat out of it",
            "I will check inside the box",
            "The contactless card works",
        ],
    );
    // The same words on their own still hold a reply back.
    all(
        Intent::Unclear,
        &[
            "알림이 왔어",
            "푸시알림 확인했어",
            "카톡 메시지 봤어",
            "이제그만",
            "그만 하자",
            "혼자 있는 중이야",
            "신경 쓰이네",
            "누가 말을 걸었어",
            "안부 인사는 했어",
            "The messages arrived",
            "He stopped by",
            "I was interrupted",
        ],
    );
}

#[test]
fn english_requests_against_unasked_or_frequent_contact() {
    all(
        Intent::Stop,
        &[
            "Please stop messaging me on your own.",
            "Don't text me out of the blue",
            "Stop contacting me unprompted",
            "Don't check in without being asked",
            "Please don't message me by yourself anymore",
            "Stop pinging me all the time",
            "Don't message me every morning",
            "Don't text me at night",
            "Do not contact me after 8 pm",
            "Stop messaging me every single day, please",
            "Don't message me on your own when I'm busy",
        ],
    );
    all(Intent::Quiet, &["Stop interrupting me every ten minutes"]);
    // A matter, a third person or a thing is no request for silence.
    all(
        Intent::Unclear,
        &[
            "Don't message me the password",
            "Don't contact the customer on your own",
            "Stop the notifications service every night",
            "Don't message me about the invoice",
            "Don't message me every time a build fails",
            "Stop messaging me every detail of the invoice",
            "Don't message me every little thing",
            "Stop messaging me constantly changing totals",
            "Don't message me all the time stamps",
            "Don't message me after each commit",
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
        "앞으로 이모지 안 썼으면 좋겠어",
        "앞으로 이모지는 쓰지 않았으면 좋겠어요.",
        "앞으로 이모지 쓰지 말아줬으면 좋겠어",
        "다음부터는 표로 정리하지 말아주셨으면 합니다",
        "앞으로 인사말은 빼줬으면 해",
        "앞으로 이모지는 빼주시면 좋겠어요",
        "앞으로 존댓말로 답했으면 좋겠어",
        "이제부터 같은 설명 안 했으면 해",
        "앞으로 반말로 했으면 좋겠어",
        "앞으로 짧게 했으면 해",
        "앞으로 짧게 요약했으면 좋겠어",
        "앞으로 존댓말로 설명하셨으면 좋겠어요",
        "앞으로 내가 준 양식으로 써줬으면 해",
        "앞으로 고객이 이해하게 설명해줬으면 해",
        "앞으로 손님이 읽도록 존댓말로 써줬으면 좋겠어",
        "앞으로 내가 물어보면 짧게 답했으면 좋겠어",
        "앞으로 내가 물어보는 것만 답해줬으면 좋겠어",
        "앞으로 회사에서 쓰는 용어로 답해줬으면 해",
        "앞으로 고객이 읽는 글은 존댓말로 써줬으면 좋겠어",
        "앞으로 엄마가 아프니까 짧게 답해줬으면 해",
        "앞으로 친구가 말하듯이 써줬으면 해",
        "앞으로 고객이 보는 문서처럼 써줬으면 좋겠어",
        "앞으로 고객이 물어보면 짧게 답해줬으면 좋겠어",
        "앞으로 사람이 많은 데서 읽으니까 짧게 했으면 해",
        "앞으로 짧게 했으면 좋겠어",
        "앞으로 숫자가 아니라 글자로 써줬으면 해",
        "앞으로 표가 아닌 문장으로 답해줬으면 좋겠어",
        "앞으로 링크가 있으면 붙여줬으면 해",
        "앞으로 설명하지 말았으면 해",
        "앞으로 이유 없이 사과하지 않았으면 좋겠어",
        "앞으로 결과는 짧게 알려줬으면 해",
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
        "앞으로 잘 부탁해",
        // How often something happens, and a task that starts now.
        "이 버그 항상 나는데 고쳐줘",
        "매번 죽는 서버 다시 시작해줘",
        "지금부터 빌드 시작해",
        "앞으로 연락하지 마",
        "항상 고마워",
        // Without a word that makes it last, it is about this answer.
        "이 문단은 빼줬으면 해",
        "앞으로 날씨 알려줬으면 좋겠어",
        "앞으로 여행지를 추천했으면 좋겠어",
        "앞으로 이 책을 요약하셨으면 좋겠어요",
        "앞으로 내가 편지를 자주 썼으면 좋겠어",
        "앞으로 나도 짧게 말했으면 좋겠어",
        // Hopes about life or somebody else.
        "앞으로 안 아팠으면 좋겠어",
        "앞으로 행복했으면 좋겠어",
        "앞으로 싸우지 않았으면 좋겠어",
        "앞으로 후회하지 않았으면 좋겠어",
        "앞으로 돈 좀 덜 썼으면 좋겠어",
        "앞으로 남편이 집안일을 해줬으면 좋겠어",
        "앞으로 회사에서 도와줬으면 해",
        "앞으로 친구가 편지는 써줬으면 좋겠어",
        "앞으로 친구가 친절하게 말해줬으면 좋겠어",
        "앞으로 친구가 편지는 자주 써줬으면 좋겠어",
        "앞으로 친구가 회사는 안 바꿨으면 좋겠어",
        "앞으로 직원이 보고서 좀 써줬으면 좋겠어",
        "앞으로 남편이 라면 끓여줬으면 좋겠어",
        "앞으로 엄마가 예전처럼 말해줬으면 좋겠어",
        "앞으로 연락하지 말아줬으면 좋겠어",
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

#[test]
fn a_call_or_the_name_of_a_thing_is_no_form_of_address() {
    use psys_behavior::speech::address;
    for words in [
        "Call me next week.",
        "Call me early tomorrow",
        "Call me this Friday",
        "이 함수를 헬퍼라고 불러줘",
        "이건 헬퍼라고 불러줘",
        "그 변수는 total이라고 불러줘",
    ] {
        assert_eq!(address(words), None, "{words}");
    }
    for (words, name) in [
        ("Call me Jo", "Jo"),
        ("나를 준이라고 불러줘", "준"),
        ("앞으로는 준이라고 불러줘", "준"),
        ("준이라고 불러줘", "준"),
    ] {
        let found = address(words).and_then(|found| found.name);
        assert_eq!(found.as_deref(), Some(name), "{words}");
    }
}

#[test]
fn a_consent_counts_in_every_plain_wording_and_never_with_a_condition() {
    use psys_behavior::speech::yes;
    for text in [
        "네, 그렇게 해 주세요",
        "네 좋습니다",
        "네, 부탁드립니다",
        "응 그렇게 해줘",
        "그렇게 해주세요.",
        "Yes, please do",
        "Sure, go ahead!",
    ] {
        assert_eq!(yes(text), Some(true), "{text}");
    }
    for text in ["아니요", "필요 없어", "No thanks"] {
        assert_eq!(yes(text), Some(false), "{text}");
    }
    for text in [
        "네, 근데 표는 빼고요",
        "please",
        "부탁드릴 게 있어요",
        "네?",
    ] {
        assert_eq!(yes(text), None, "{text}");
    }
}
