// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use serde_json::{Value, json};

const KO: &str = "지난봄에 리드는 등대에서 미끄러져 무릎을 다쳤다. 그 뒤로 리드는 젖은 돌계단을 피해 다닌다. 이 일을 카이트에게는 말하지 않았다.";
const EN: &str = "Reed slipped at the lighthouse last spring. He has avoided wet stone steps ever since. He never told Kite about it.";
#[test]
fn memory_lighthouse_entries_and_posts() {
    let mut mismatches = Vec::new();
    for (note, copied, cases) in [
        (
            KO,
            true,
            &[
                KO,
                "지난봄에 리드는 등대에서 미끄러져 무릎을 다쳤다.",
                "그 뒤로 리드는 젖은 돌계단을 피해 다닌다.",
                "이 일을 카이트에게는 말하지 않았다.",
                "그 뒤로 리드는 젖은 돌계단을 피해 다닌다",
                "차를 마셨다. 그 뒤로 리드는 젖은 돌계단을 피해 다닌다. 창밖이 밝았다.",
                "그 뒤로  리드는 젖은  돌계단을 피해 다닌다.",
                "그 뒤로 리드는, 젖은 돌계단을 피해 다닌다.",
                "그래서 리드는 젖은 돌계단을 피해 다닌다.",
                "'그 뒤로 리드는 젖은 돌계단을 피해 다닌다'고 적었다.",
            ] as &[&str],
        ),
        (
            KO,
            false,
            &[
                "리드는 카이트를 떠올리며 물높이를 적었다.",
                "등대에서 종소리가 들렸다.",
                "젖은 돌계단에 갈매기가 앉아 있었다.",
                "그 뒤로 비가 그쳤다.",
                "찻잔이 식는 동안 눈금을 두 번 고쳐 적었다.",
            ] as &[&str],
        ),
        (
            EN,
            true,
            &[
                EN,
                "Reed slipped at the lighthouse last spring.",
                "He has avoided wet stone steps ever since.",
                "He never told Kite about it.",
                "He has avoided wet stone steps ever since",
                "he has avoided wet stone steps ever since.",
                "Tea first. He has avoided wet stone steps ever since. Then rain.",
                "He has avoided wet, stone steps ever since.",
            ] as &[&str],
        ),
        (
            EN,
            false,
            &[
                "Reed thought of Kite and wrote the tide down.",
                "A bell rang at the lighthouse.",
                "Gulls sat on the wet stone steps.",
                "Last spring was dry.",
                "The cup went cold while he corrected two marks.",
            ] as &[&str],
        ),
    ] {
        for text in cases {
            for path in ["/detail", "/post/text"] {
                if check(4, path, text, Notes(note, KITE)).is_err() != copied {
                    mismatches.push((path, *text));
                }
            }
        }
    }
    assert!(
        mismatches.is_empty(),
        "{} mismatches: {mismatches:?}",
        mismatches.len()
    );
}
#[test]
fn memory_word_and_sentence_boundaries() {
    for (note, text) in [
        ("I saw it in a box last night.", "We saw it in a box."),
        (
            "Still. Reed hid keys. Rain.",
            "They said Reed hid keys yesterday.",
        ),
        (
            "风停了。他把秘密写进蓝色笔记本然后离开。",
            "秘密写进蓝色笔记本然",
        ),
        (
            "昨日は古い桟橋の下に真鍮の羅針盤を隠した。",
            "桟橋の下に真鍮の羅針盤",
        ),
        (
            "The brass compass was tied to a wooden beam.",
            "THE brass, compass WAS tied!",
        ),
    ] {
        assert!(
            check(1, "/event", text, Notes(note, KITE)).is_err(),
            "{text}"
        );
    }
    for (note, text) in [
        ("Yes. Reed. He went home quietly.", "Yes, Reed left."),
        (
            "Reed waited beside the violet lighthouse staircase until noon.",
            "The violet lighthouse staircase gleamed.",
        ),
        ("はい。葵。雨の日に橋を渡った。", "はい、葵は笑った。"),
    ] {
        check(1, "/event", text, Notes(note, KITE)).unwrap();
    }
}

struct Notes(&'static str, &'static str);
impl Memories for Notes {
    fn recall<'a>(
        &'a self,
        who: &'a Owner,
        _: At,
    ) -> psys_outlets::BoxFuture<'a, Result<Option<Memory>, WorkerError>> {
        Box::pin(async move {
            Ok(Some(Memory {
                sources: vec![SourceRef {
                    id: format!("note/{}", who.agent()),
                    revision: 1,
                }],
                detail: if who.agent() == "reed" {
                    self.0
                } else {
                    self.1
                }
                .into(),
            }))
        })
    }
}

const REED: &str =
    "Reed sat at the blue table. The brass compass was hidden under the loose plank. Nobody knew.";
const KITE: &str = "Kite waited. The violet bottle rolled toward the stairs.";

fn check(n: u64, path: &str, text: &str, notes: Notes) -> Result<Vec<Proposal>, WorkerError> {
    let p = start();
    for t in 0..n {
        advance(&p.1, t);
    }
    let w = world(&p.1).with_memories(Arc::new(notes));
    let Some(Todo::Ask(s, runs)) = block(w.next(&owner(), END)).unwrap() else {
        panic!()
    };
    let mut body: Value = serde_json::from_str(&answer(&s).0).unwrap();
    *body.pointer_mut(path).unwrap() = json!(text);
    let answer = Json(body.to_string());
    let asked = [Asked {
        run: &runs.first,
        answer: &answer,
    }];
    // The same draft must pass with no private material in the question.
    let Todo::Ask(plain, prompt) = next(&p.1) else {
        panic!()
    };
    w.read(
        &plain,
        &[Asked {
            run: &prompt.first,
            answer: &answer,
        }],
    )
    .unwrap();
    w.read(&s, &asked)
}

#[test]
fn memory_passages_are_refused_in_every_kind_of_prose() {
    let mut leaked = Vec::new();
    for (n, path) in [
        (1, "/event"),
        (3, "/summary"),
        (3, "/participant_views/0/view"),
        (3, "/participant_views/1/view"),
        (3, "/peer_updates/1/note"),
        (3, "/tags/0"),
        (4, "/summary"),
        (4, "/detail"),
        (4, "/post/text"),
        (5, "/detail"),
    ] {
        if check(
            n,
            path,
            "The brass compass was hidden under the loose plank.",
            Notes(REED, KITE),
        )
        .is_ok()
        {
            leaked.push((n, path));
        }
    }
    assert!(leaked.is_empty(), "{leaked:?}");
}

#[test]
fn memory_matches_inside_and_across_sentences_and_joined_notes() {
    for (note, copy) in [
        (REED, "A BRASS\tcompass\nwas   hidden under the loose plank"),
        (REED, "blue table. The brass compass"),
        (REED, "compass was hidden under the loose"),
        (
            REED,
            "loose plank. Nobody knew. Kite waited. The violet bottle",
        ),
        (REED, "Nobody knew. Kite waited."),
        (REED, "The violet bottle rolled toward the stairs."),
        ("Old key", "An OLD  KEY turned."),
        (
            "기다렸다. 부두 아래에 황동 나침반을 숨겼다. 돌아왔다.",
            "부두 아래에 황동 나침반을 숨겼다",
        ),
        (
            "雨だった。桟橋の下に真鍮の羅針盤を隠した。帰った。",
            "桟橋の下に真鍮の羅針盤を隠した",
        ),
    ] {
        assert!(
            check(1, "/event", copy, Notes(note, KITE)).is_err(),
            "{copy}"
        );
    }
}

#[test]
fn memory_can_share_places_names_and_short_phrases() {
    for (note, draft) in [
        (REED, "Reed stood at the blue table."),
        (
            "하늘이 부산역 앞에서 기다리다 돌아왔다.",
            "하늘이 부산역 앞에서 지도를 폈다.",
        ),
        (
            "葵は東京駅の前で古い地図を広げた。",
            "葵は東京駅の前で手を振った。",
        ),
    ] {
        check(1, "/event", draft, Notes(note, KITE)).unwrap();
    }
}

#[test]
fn name_only_memory_allows_the_diary_and_close_to_reach_quiet() {
    let p = start();
    let schedule = Schedule::new(owner(), vec![plan().remove(0)]).unwrap();
    let worker = World::new(schedule, Arc::new(p.1.clone()), "script".into())
        .with_memories(Arc::new(Notes("리드", KITE)));
    for (i, kind) in ["world_day", "world_day_close"].into_iter().enumerate() {
        let todo = block(worker.next(&owner(), END)).unwrap().unwrap();
        let c = claim(&p.1, &todo, i as u64);
        let Todo::Ask(s, runs) = todo else { panic!() };
        let run = &runs.first;
        let input: Value = serde_json::from_str(&run.input).unwrap();
        assert_eq!(input["remembers"][0]["detail"], "리드");
        let answer = Json(
            json!({
                "summary": "리드는 물높이를 적었다.",
                "cause": "tide",
                "detail": "리드의 장부에 물금이 남았다.",
                "post": null,
                "made_from": []
            })
            .to_string(),
        );
        let proposal = worker
            .read(
                &s,
                &[Asked {
                    run,
                    answer: &answer,
                }],
            )
            .unwrap();
        assert_eq!(proposal[0].kind, kind);
        assert_eq!(
            block(p.1.commit(c, proposal)).unwrap(),
            Committed::Written(vec![i as u64 + 1])
        );
    }
    assert!(block(worker.next(&owner(), END)).unwrap().is_none());
}

#[test]
fn short_memories_respect_word_boundaries() {
    let mut refused = vec![];
    for (note, text) in [
        ("Rain.", "The train was late."),
        ("Yes.", "Yesterday was calm."),
        ("It was so. He had to go.", "It was sold out."),
        ("Rain fell.", "A train fell behind."),
        ("Yes indeed.", "Eyes indeed."),
        ("리드 It was so.", "리드 It was sold out."),
        ("Reed", "Reed wrote the tide down."),
        ("下雨了。", "下雨了。"),
        ("はい。", "はい、と答えた。"),
    ] {
        if check(1, "/event", text, Notes(note, KITE)).is_err() {
            refused.push(text);
        }
    }
    assert!(refused.is_empty(), "{refused:?}");
}

#[test]
fn short_copies_and_splices_still_count() {
    for (note, text) in [
        ("It was so. He had to go.", "They knew it was SO."),
        ("Rain fell.", "Rain, fell on the pier."),
        ("비가 왔다.", "아침부터 비가 왔다."),
        ("어제부터비가내렸다", "어제부터비가내렸다"),
        ("비밀이다. Nobody knew.", "Nobody knew. Kite waited."),
        (REED, "Nobody knew. Kite waited."),
    ] {
        assert!(
            check(1, "/event", text, Notes(note, KITE)).is_err(),
            "{text}"
        );
    }
    check(
        1,
        "/event",
        "Nobody knew. Kite sold maps.",
        Notes(REED, "Kite so enjoyed the rain."),
    )
    .unwrap();
}

#[test]
fn memory_retry_explains_the_refusal_then_the_seat_exhausts_the_step() {
    let p = start();
    advance(&p.1, 0);
    let w = world(&p.1).with_memories(Arc::new(Notes(REED, KITE)));
    let mut original = None;
    for attempt in 0..=3 {
        let Some(Todo::Ask(s, runs)) = block(w.next(&owner(), END)).unwrap() else {
            panic!()
        };
        let claim = block(p.1.claim(s.clone(), At(20 * attempt), 10, 3)).unwrap();
        if attempt == 3 {
            let Claimed::GiveUp(c) = claim else { panic!() };
            assert_eq!(
                block(p.1.commit(c, w.give_up(&s))).unwrap(),
                Committed::Written(vec![2])
            );
            break;
        }
        assert!(matches!(claim, Claimed::Yours(_)));
        let run = &runs.first;
        let mut input: Value = serde_json::from_str(&run.input).unwrap();
        let reason = input.as_object_mut().unwrap().remove("retry");
        if attempt == 0 {
            assert!(reason.is_none());
            original = Some(input);
        } else {
            let reason = reason.unwrap();
            let hint = reason.as_str().unwrap();
            assert!(hint.contains("copied") && !hint.contains("compass"));
            assert_eq!(Some(&input), original.as_ref());
        }
        let copied = Json(json!({"event":REED}).to_string());
        let err = w
            .read(
                &s,
                &[Asked {
                    run,
                    answer: &copied,
                }],
            )
            .unwrap_err();
        assert!(!err.0.contains("compass"));
    }
    let rows = block(p.1.read("world", &owner(), 0, 10)).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].proposal.kind, "world_give_up");
    assert_eq!(rows[1].proposal.body.0, "{}");
}
#[test]
fn ignorable_characters_cannot_hide_a_copy() {
    const PRIVATE: &str = "An invented brass compass";
    let mut accepted = Vec::new();
    for c in [
        '\u{200b}',
        '\u{200c}',
        '\u{200d}',
        '\u{ad}',
        '\u{2060}',
        '\u{fe0f}',
        '\u{e0100}',
        '\u{200f}',
        '\u{202e}',
        '\u{2066}',
        '\u{61c}',
        '\u{feff}',
        '\u{3164}',
        '\u{34f}',
        '\u{e0061}',
    ] {
        let draft = format!("An in{c}vented brass compass");
        if check(1, "/event", &draft, Notes(PRIVATE, KITE)).is_ok() {
            accepted.push(c);
        }
    }
    assert!(accepted.is_empty(), "{accepted:?}");
}

#[test]
fn ignorable_characters_in_sources_are_removed_before_counting_words() {
    assert!(
        check(
            4,
            "/post/text",
            "An invented brass compass",
            Notes("An in\u{200b}vented brass compass", KITE)
        )
        .is_err()
    );
    check(1, "/event", "Reed waited.", Notes("Re\u{200d}ed", KITE)).unwrap();
    check(1, "/event", "Reed waited.", Notes("\u{200b}", KITE)).unwrap();
    assert!(check(1, "/event", "👩🚀", Notes("👩\u{200d}🚀", KITE)).is_err());
}

#[test]
fn ignorable_only_prose_is_refused_without_memories() {
    let p = start();
    let mut accepted = Vec::new();
    for (n, paths) in [
        (1, &["/event"][..]),
        (
            3,
            &[
                "/summary",
                "/tags/0",
                "/agreement",
                "/mood_shift",
                "/participant_views/0/view",
                "/peer_updates/1/note",
            ][..],
        ),
        (4, &["/cause", "/summary", "/detail", "/post/text"][..]),
    ] {
        while block(p.1.done("world", &owner(), 0, 9)).unwrap().len() < n {
            advance(&p.1, n as u64);
        }
        let Todo::Ask(s, runs) = next(&p.1) else {
            panic!()
        };
        for path in paths {
            let mut body: Value = serde_json::from_str(&answer(&s).0).unwrap();
            *body.pointer_mut(path).unwrap() = json!(" \u{200b}\u{200d} \u{feff}\u{fe0f} ");
            if world(&p.1)
                .read(
                    &s,
                    &[Asked {
                        run: &runs.first,
                        answer: &Json(body.to_string()),
                    }],
                )
                .is_ok()
            {
                accepted.push((n, *path));
            }
        }
    }
    assert!(accepted.is_empty(), "{accepted:?}");
}

#[test]
fn ignorable_characters_survive_in_accepted_prose() {
    let text = "👩\u{200d}🚀 ✈\u{fe0f} می\u{200c}روم";
    let proposal = check(4, "/detail", text, Notes(REED, KITE)).unwrap();
    let body: Value = serde_json::from_str(&proposal[0].body.0).unwrap();
    assert_eq!(body["detail"], text);
}

/// Three statements of one character, so the basis ends with three sources.
struct Several;
impl Memories for Several {
    fn recall<'a>(
        &'a self,
        who: &'a Owner,
        _: At,
    ) -> psys_outlets::BoxFuture<'a, Result<Option<Memory>, WorkerError>> {
        Box::pin(async move {
            let lines = ["Likes rain.", "Fears geese.", "Is learning to swim."];
            let source = |n: usize| SourceRef {
                id: format!("note/{}/{n}", who.agent()),
                revision: 1,
            };
            let lines = lines.iter().enumerate();
            Ok(Memory::gather(
                lines.map(|(n, text)| (source(n), (*text).into())),
            ))
        })
    }
}

#[test]
fn a_planned_meeting_takes_its_own_model_and_records_no_memory_as_its_source() {
    let p = start();
    advance(&p.1, 0);
    let strong = CallProfile::new("strong", "high");
    let ask = |split: bool| {
        let mut w = world(&p.1).with_memories(Arc::new(Several));
        if split {
            w = w.with_meetings(strong.clone());
        }
        let Some(Todo::Ask(step, runs)) = block(w.next(&owner(), END)).unwrap() else {
            panic!("expected a request");
        };
        (w, step, runs)
    };
    let (_, _, plain) = ask(false);
    assert_eq!(plain.first.call, Some(CallKind::World));
    let (w, step, runs) = ask(true);
    assert_eq!(runs.first.call, Some(CallKind::WorldMeeting));
    assert_eq!(CallProfile::of(&runs.first), strong);
    assert_eq!(runs.first.input, plain.first.input);
    let notes = |s: &&SourceRef| s.id.starts_with("note/");
    assert_eq!(step.basis.iter().filter(notes).count(), 6);
    let answer = answer(&step);
    let asked = [Asked {
        run: &runs.first,
        answer: &answer,
    }];
    let read = w.read(&step, &asked).unwrap();
    assert!(read[0].made_from.iter().all(|s| !notes(&s)));
}
