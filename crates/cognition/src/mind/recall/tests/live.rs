// SPDX-License-Identifier: AGPL-3.0-only
//! What a message of a running conversation brings along.
use super::*;

fn live<'a>(o: &'a Owner, question: &'a str) -> Query<'a> {
    let mut q = Query::new(o, question, Moment(1_000));
    q.once = true;
    q.limits = q.limits.live(question, &[o.agent()], false);
    q
}

fn rows(found: &Recall) -> Vec<Value> {
    let Some(note) = &found.note else {
        return vec![];
    };
    let json: Value = serde_json::from_str(&note.text).unwrap();
    json["memory_data"].as_array().unwrap().clone()
}

fn by(n: u64, speaker: &str, text: &str) -> Said {
    Said {
        speaker: speaker.into(),
        person: speaker == "reader",
        other: false,
        ..line(n, text)
    }
}

fn of(line: &Said, text: &str) -> Claim {
    let mut claim = claim(line.place, text);
    claim.holder.clone_from(&line.speaker);
    claim.evidence[0].end = line.text.len().try_into().unwrap();
    claim
}

#[test]
fn an_original_and_what_was_drawn_from_it_never_stand_side_by_side() {
    // Both speakers, short and up to 2 KB, with one or several statements each.
    let mut lines = Vec::new();
    let mut claims = Vec::new();
    for n in 1..=8_u64 {
        let speaker = if n % 2 == 0 { "a" } else { "reader" };
        let more = "회상 경로는 네 갈래로 나뉜다. ".repeat(if n > 4 { 60 } else { 0 });
        let line = by(
            n * 10,
            speaker,
            &format!("아트로포스 회상 {n}번 상태는 정상이다. {more}"),
        );
        for part in 0..n % 3 + 1 {
            let end = ["정상", "이상 없음", "회상 정상"][part as usize];
            let text = format!("아트로포스 {n}번 상태 {end}");
            claims.push((n * 10 + part, of(&line, &text)));
        }
        lines.push(line);
    }
    let view = load(lines.clone(), claims.clone());
    let o = owner("a");
    for once in [true, false] {
        for question in [
            "아트로포스 이상한점없냐",
            "아트로포스 회상 상태",
            "아트로포스 요약",
        ] {
            let mut q = live(&o, question);
            q.once = once;
            let shown = rows(&run(recall(&view, &q)).unwrap());
            assert!(!shown.is_empty());
            for line in &lines {
                let n = line.place / 10;
                let stamp = |row: &&Value| row["said"] == shown_at(line);
                let same: Vec<_> = shown.iter().filter(stamp).collect();
                let original = same.iter().any(|row| row["original"].is_string());
                let statement = same.iter().any(|row| row["fact"].is_string());
                assert!(!(original && statement), "{question} {n}: {same:?}");
            }
        }
    }
}

fn shown_at(line: &Said) -> Value {
    hints::timestamp(line.at, line.utc_offset_min).into()
}

#[test]
fn what_was_told_in_other_words_does_not_return_as_its_original() {
    let reply = by(
        1,
        "a",
        &format!("포트 설정은 {}", "길게 설명한 내용이다. ".repeat(60)),
    );
    let fact = of(&reply, "포트를 8123으로 바꿨다");
    let view = load(vec![reply.clone()], vec![(1, fact)]);
    let o = owner("a");
    let mut q = live(&o, "포트");
    let first = run(recall(&view, &q)).unwrap();
    assert_eq!(rows(&first).len(), 1);
    assert!(rows(&first)[0]["fact"].is_string());
    q.given = &first.delivered;
    assert_eq!(run(recall(&view, &q)).unwrap().note, None);
}

#[test]
fn greetings_and_commands_take_no_place_in_a_live_note() {
    let small = ["헬로", "/exit", "여기까지 할게", "안녕!", "뭐하니"];
    let mut lines: Vec<_> = (1..)
        .zip(small)
        .map(|(n, text)| by(n, "reader", text))
        .collect();
    lines.push(by(6, "reader", "헬로 월드 예제는 examples 폴더에 있어"));
    let view = load(lines, vec![]);
    let o = owner("a");
    // By words, by meaning and as the turns around a match.
    let mut q = live(&o, "헬로 안녕 예제 어디 있지");
    q.vector = &[0., 1.];
    let shown = rows(&run(recall(&view, &q)).unwrap());
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert!(shown[0]["original"].as_str().unwrap().contains("examples"));
    // The host can call the person by another name.
    let view_named = load(vec![by(1, "a", "안녕 준!")], vec![]);
    let mut named = live(&o, "안녕 준 어디 있지");
    assert!(run(recall(&view_named, &named)).unwrap().note.is_some());
    named.person_label = "준";
    assert_eq!(run(recall(&view_named, &named)).unwrap().note, None);
    // A direct search still finds each of them.
    q.once = false;
    assert_eq!(rows(&run(recall(&view, &q)).unwrap()).len(), 6);
}

#[test]
fn a_short_question_brings_a_few_short_entries() {
    // The live case: dozens of matches by one name, most of them long replies.
    let long = "아트로포스는 대화에서 기억을 뽑는다. ".repeat(90);
    let lines: Vec<_> = (1..=60)
        .map(|n| {
            let speaker = if n % 3 == 0 { "reader" } else { "a" };
            let text = if speaker == "a" { &*long } else { "" };
            by(n * 10, speaker, &format!("아트로포스 기록 {n}. {text}"))
        })
        .collect();
    let view = load(lines, vec![]);
    let o = owner("a");
    let q = live(&o, "아트로포스 이상한점없냐");
    let found = run(recall(&view, &q)).unwrap();
    let shown = rows(&found);
    assert!((6..=12).contains(&shown.len()), "{}", shown.len());
    for row in shown.iter().filter(|row| row["who"] == "a") {
        assert!(row["original"].as_str().unwrap().chars().count() <= 400);
    }
    assert!(found.note.unwrap().text.chars().count() < 7_000);
    // The name still reaches everything when the question asks for everything.
    let wide = live(&o, "아트로포스 기록을 전부 순서대로 알려줘");
    let wide = rows(&run(recall(&view, &wide)).unwrap());
    assert!(wide.len() > shown.len(), "{}", wide.len());
}

#[test]
fn what_an_earlier_version_laid_in_the_persons_mouth_is_not_recalled() {
    let reply = by(1, "a", "아트로포스에는 아직 화면이 없습니다.");
    let wrong = of(&reply, "사용자는 아트로포스에 화면이 없다고 설명했다.");
    let request = by(5, "reader", "아트로포스에 화면을 달아 줘");
    let right = of(&request, "사용자는 아트로포스 화면을 요청했다.");
    let view = load(vec![reply, request], vec![(1, wrong), (5, right)]);
    let o = owner("a");
    let found = run(recall(&view, &live(&o, "아트로포스 화면"))).unwrap();
    let hits: Vec<_> = found.ranking.hits.iter().map(|hit| &hit.item).collect();
    assert!(!hits.contains(&&Item::Claim(1)) && hits.contains(&&Item::Claim(5)));
    assert!(!found.note.unwrap().text.contains("설명했다"));
}

#[test]
fn a_fact_that_was_cut_out_of_its_original_still_has_its_say() {
    let filler = "그날은 이런저런 이야기를 오래 나눴다. ".repeat(40);
    let said = format!("아트로포스 배포 이야기. {filler}회의실 번호는 8123이다. {filler}");
    for speaker in ["reader", "a"] {
        let source = by(1, speaker, &said);
        let fact = of(&source, "아트로포스 회의실은 8123호다");
        let view = load(vec![source], vec![(1, fact)]);
        let o = owner("a");
        // Only the original mentions the deployment, so it has to be there.
        let mut q = live(&o, "아트로포스 배포");
        q.limits.full_chars = 300;
        q.limits.person_chars = 300;
        q.limits.preview_chars = 300;
        let found = run(recall(&view, &q)).unwrap();
        let text = found.note.unwrap().text;
        assert!(
            text.contains("배포 이야기") && text.contains("8123"),
            "{text}"
        );
    }
}

#[test]
fn small_talk_brings_little_and_today_alone_asks_for_no_period() {
    let long = "오늘 하루도 배포 이야기를 길게 했다. ".repeat(60);
    let lines: Vec<_> = (1..=60)
        .map(|n| {
            by(
                n * 10,
                if n % 2 == 0 { "a" } else { "reader" },
                &format!("{n}. {long}"),
            )
        })
        .collect();
    let view = load(lines, vec![]);
    let o = owner("a");
    let now = Moment(1_798_872_697_473);
    let ask = |question: &'static str| {
        let mut q = live(&o, question);
        let period = hints::gathers_period(question, now, Some(540));
        q.limits = Limits::default().live(question, &[o.agent()], period);
        let note = run(recall(&view, &q)).unwrap().note;
        let text = note.map(|note| note.text).unwrap_or_default();
        (q.limits.items.unwrap(), text.chars().count())
    };
    let (items, size) = ask("오늘 하루어때");
    assert!(items <= 3 && size <= 1_500, "{items} {size}");
    for question in [
        "오늘 배포 어때?",
        "My knee hurts today",
        "I was so tired today",
        "오늘 회의 때문에 피곤했어",
    ] {
        assert!(ask(question).0 < 24, "{question}");
    }
    for question in [
        "오늘 뭐 했지?",
        "오늘 배포한 거 있었어?",
        "지난주에 산 책",
        "What did I do today?",
        "Was the deploy finished today",
        "오늘 배포했던 일 정리해줘",
    ] {
        assert_eq!(ask(question).0, 24, "{question}");
    }
}
