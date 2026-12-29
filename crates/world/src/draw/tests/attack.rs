// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
const MIN: u64 = 60_000;

#[test]
fn a_gap_leaves_the_latest_three_waiting_times() {
    let p = start();
    let slots = (6..=10).map(|h| At(h * HOUR)).collect();
    let w = on(&p.1, vec![day("ada", slots, vec![], vec![])]);
    let now = At(11 * HOUR);
    let reply = entry("The air was cold.");
    let (gap, kind, _) = go(&p.1, &w, now, 0, &reply).unwrap();
    assert_eq!(kind, "world_gap");
    assert_eq!(gap.key.0, format!("gap/ada/{}/{}", 6 * HOUR, 7 * HOUR));
    for h in 8..=10 {
        let (s, kind, _) = go(&p.1, &w, now, h, &reply).unwrap();
        assert_eq!(kind, "world_day");
        assert_eq!(s.key.0, format!("day/ada/named/watch/{}", h * HOUR));
    }
    assert!(block(w.next(&owner(), now)).unwrap().is_none());
}
fn on(seat: &Seat, plan: Vec<Activity>) -> World {
    World::new(
        Schedule::new(owner(), plan).unwrap(),
        Arc::new(seat.clone()),
        "script".into(),
    )
}
fn someone(id: &str) -> Participant {
    Participant {
        agent_id: id.into(),
        character: "Quiet.".into(),
        place: "blue table".into(),
        free: true,
        stance: "calm".into(),
    }
}
fn day(
    id: &str,
    slots: Vec<At>,
    observations: Vec<Observation>,
    basis: Vec<SourceRef>,
) -> Activity {
    Activity::Journal(Day {
        name: "watch".into(),
        agent: someone(id),
        slots,
        close: END,
        observations,
        basis,
    })
}
fn src(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}
fn entry(detail: &str) -> Json {
    Json(format!(
        r#"{{"cause":"walk","summary":"A walk.","detail":"{detail}","made_from":[],"post":null}}"#
    ))
}
fn go(seat: &Seat, w: &World, now: At, t: u64, reply: &Json) -> Option<(Step, String, String)> {
    let todo = block(w.next(&owner(), now)).unwrap()?;
    let c = claim(seat, &todo, t);
    let s = step(&todo).clone();
    let (p, input) = match todo {
        Todo::Ready(_, p) => (p, String::new()),
        Todo::Ask(s, q) => (
            w.read(
                &s,
                &[Asked {
                    run: &q.first,
                    answer: reply,
                }],
            )
            .unwrap(),
            q.first.input.clone(),
        ),
    };
    let kind = p[0].kind.clone();
    assert!(matches!(
        block(seat.commit(c, p)).unwrap(),
        Committed::Written(_)
    ));
    Some((s, kind, input))
}
/// Five characters, each with one slot, a minute apart. The caller wakes the world once an hour.
#[test]
fn a_world_of_five_is_lived_and_not_skipped() {
    let p = start();
    let names = ["ada", "ben", "cleo", "dov", "eli"];
    let plan = names
        .iter()
        .enumerate()
        .map(|(i, n)| day(n, vec![At(10 * HOUR + i as u64 * MIN)], vec![], vec![]))
        .collect();
    let w = on(&p.1, plan);
    let mut kinds = vec![];
    while let Some((_, k, _)) = go(
        &p.1,
        &w,
        At(11 * HOUR),
        kinds.len() as u64,
        &entry("The air was cold."),
    ) {
        kinds.push(k);
    }
    assert_eq!(
        kinds.iter().filter(|k| *k == "world_day").count(),
        5,
        "an hour after the first slot: {kinds:?}"
    );
}
/// Two friends meet at nine and again at eleven.
#[test]
fn a_second_meeting_knows_of_the_first() {
    let p = start();
    let mut plan = plan();
    plan.remove(0);
    let mut later = plan[0].clone();
    if let Activity::Meet(m) = &mut later {
        m.at = At(11 * HOUR);
        m.topic = "Walk along the coast.".into();
    }
    plan.push(later);
    let w = on(&p.1, plan);
    let mut t = 0;
    for _ in 0..4 {
        let todo = block(w.next(&owner(), At(9 * HOUR))).unwrap().unwrap();
        let a = match &todo {
            Todo::Ask(s, _) => answer(s),
            _ => Json("{}".into()),
        };
        drop(todo);
        go(&p.1, &w, At(9 * HOUR), t, &a).unwrap();
        t += 1;
    }
    go(&p.1, &w, END, t, &Json("{}".into())).unwrap();
    let Some(Todo::Ask(_, q)) = block(w.next(&owner(), END)).unwrap() else {
        panic!()
    };
    let seen = [
        "compared charts",
        "mark was missing",
        "Careful eye",
        "Quiet precision",
        "coast had shifted",
        "laid the tide chart",
        "traced the shifted",
    ]
    .iter()
    .any(|s| q.first.input.contains(s));
    assert!(
        seen,
        "nothing of the first meeting is there: {}",
        q.first.input
    );
    let input: serde_json::Value = serde_json::from_str(&q.first.input).unwrap();
    let history = &input["history"];
    assert_eq!(history[0]["agent_id"], "kite");
    assert_eq!(history[0]["peer_update"]["note"], "Quiet precision.");
    assert_eq!(history[0]["events"][0]["detail"], "The coast had shifted.");
    assert!(!history[0].to_string().contains("missing"));
    assert_eq!(history[1]["agent_id"], "reed");
    assert_eq!(history[1]["peer_update"]["note"], "Careful eye.");
    assert_eq!(
        history[1]["events"][0]["detail"],
        "A tide mark was missing."
    );
    assert!(!history[1].to_string().contains("shifted"));
}
/// Under #85 an event outlives its outside cause.
#[test]
fn a_committed_event_stays_when_its_outside_source_is_withdrawn() {
    let p = start();
    let s = src("invite");
    p.put(&s);
    let w = on(&p.1, vec![day("ada", vec![At(10 * HOUR)], vec![], vec![s])]);
    go(&p.1, &w, At(10 * HOUR), 0, &entry("The air was cold.")).unwrap();
    assert_eq!(block(p.1.read("world", &owner(), 0, 9)).unwrap().len(), 1);
    p.withdraw("invite");
    assert_eq!(
        block(p.1.read("world", &owner(), 0, 9)).unwrap().len(),
        1,
        "the lived hour is gone"
    );
}
/// One observation of the morning is forgotten. The day goes on without it.
#[test]
fn a_forgotten_observation_does_not_end_the_day() {
    let p = start();
    let (a, b) = (src("a"), src("b"));
    p.put(&a);
    p.put(&b);
    let seen = |s: &SourceRef, d: &str| Observation {
        agent_id: "ada".into(),
        occurred_at: At(8 * HOUR),
        learned_at: At(8 * HOUR),
        source: s.clone(),
        how: How::Witnessed,
        detail: d.into(),
    };
    let w = on(
        &p.1,
        vec![day(
            "ada",
            vec![At(10 * HOUR), At(11 * HOUR)],
            vec![seen(&a, "Rain."), seen(&b, "A red boat.")],
            vec![],
        )],
    );
    p.withdraw("a");
    let mut kinds = vec![];
    while let Some((_, k, input)) = go(
        &p.1,
        &w,
        END,
        kinds.len() as u64,
        &entry("The air was cold."),
    ) {
        assert!(!input.contains("Rain."));
        kinds.push(k);
    }
    assert_eq!(kinds, ["world_day", "world_day", "world_day_close"]);
}
/// The event is good, only the clock of its post is wrong: seconds and not milliseconds.
#[test]
fn a_wrong_post_time_does_not_cost_the_event() {
    let p = start();
    let w = on(&p.1, vec![day("ada", vec![At(10 * HOUR)], vec![], vec![])]);
    let Some(Todo::Ask(s, q)) = block(w.next(&owner(), At(10 * HOUR))).unwrap() else {
        panic!()
    };
    let reply = Json(r#"{"cause":"walk","summary":"A walk.","detail":"The air was cold.","made_from":[],"post":{"who":"ada","text":"Cold today.","posted_at":36000}}"#.into());
    let got = w.read(
        &s,
        &[Asked {
            run: &q.first,
            answer: &reply,
        }],
    );
    assert!(got.is_ok(), "{:?}", got.err());
    let body: serde_json::Value = serde_json::from_str(&got.unwrap()[0].body.0).unwrap();
    assert_eq!(body["post"]["posted_at"], 10 * HOUR);
    assert!(!q.first.instructions.contains("posted_at"));
    assert!(!q.first.shape.schema.0.contains("posted_at"));
}

#[test]
fn one_action_in_the_language_of_the_character_material() {
    let p = start();
    let mut activities = plan();
    let Activity::Meet(m) = &mut activities[1] else {
        panic!()
    };
    m.participants[0].character = "조수의 높이를 꼼꼼하게 기록한다.".into();
    m.participants[1].character = "해안선을 그리는 지도 제작자다.".into();
    m.topic = "번진 해도와 조수 기록을 비교한다.".into();
    let w = on(&p.1, activities);
    go(&p.1, &w, END, 0, &Json("{}".into())).unwrap();
    let Some(Todo::Ask(s, q)) = block(w.next(&owner(), END)).unwrap() else {
        panic!()
    };
    let run = &q.first;
    assert!(
        run.instructions
            .contains("language of the character material")
    );
    assert!(run.input.contains("해안선"));
    let draw = |event: &str| {
        let answer = Json(serde_json::json!({"event":event,"post":null}).to_string());
        w.read(
            &s,
            &[Asked {
                run,
                answer: &answer,
            }],
        )
    };
    assert!(draw("Dr. Kim arrived.").is_ok());
    assert!(run.instructions.contains("one short sentence"));
    assert!(draw("Dr. Kim arrived. The tide rose.").is_ok());
    assert!(draw("해도를 펼쳤다. 조수가 밀려왔다.").is_ok());
    assert!(draw("  ").is_err());
    assert!(draw(&"a".repeat(2048)).is_ok());
    assert!(draw(&"a".repeat(2049)).is_err());
    let event = "파란 탁자 위에 지도를 펼쳤다.";
    let proposal = draw(event).unwrap();
    assert!(proposal[0].body.0.contains(event));
}

#[test]
fn either_character_gap_closes_the_meeting_but_keeps_the_other_entry_after_restart() {
    for (busy, other) in [("kite", "reed"), ("reed", "kite")] {
        let mut p = start();
        let activities = vec![
            plan().remove(1),
            day(
                busy,
                (10..=12).map(|h| At(h * HOUR)).collect(),
                vec![],
                vec![],
            ),
            day(other, vec![At(9 * HOUR)], vec![], vec![]),
        ];
        let now = At(12 * HOUR);
        let reply = entry("The air was cold.");
        let (gap, kind, _) = go(&p.1, &on(&p.1, activities.clone()), now, 0, &reply).unwrap();
        assert_eq!(kind, "world_gap");
        assert_eq!(gap.key.0, format!("gap/{busy}/{0}/{0}", 9 * HOUR));
        p.reopen();
        let w = on(&p.1, activities);
        for (t, (id, h)) in [(other, 9), (busy, 10), (busy, 11), (busy, 12)]
            .into_iter()
            .enumerate()
        {
            let (s, kind, _) = go(&p.1, &w, now, t as u64 + 1, &reply).unwrap();
            assert_eq!(kind, "world_day");
            assert_eq!(s.key.0, format!("day/{id}/named/watch/{}", h * HOUR));
        }
        assert!(block(w.next(&owner(), now)).unwrap().is_none());
    }
}

mod more {
    use super::*;
    /// ada has five waiting times, ben has one between her two oldest.
    #[test]
    fn a_busy_character_does_not_cost_another_their_only_hour() {
        let p = start();
        let w = on(
            &p.1,
            vec![
                day(
                    "ada",
                    (6..=10).map(|h| At(h * HOUR)).collect(),
                    vec![],
                    vec![],
                ),
                day("ben", vec![At(6 * HOUR + 30 * MIN)], vec![], vec![]),
            ],
        );
        let mut done = vec![];
        while let Some((s, k, _)) = go(
            &p.1,
            &w,
            At(11 * HOUR),
            done.len() as u64,
            &entry("The air was cold."),
        ) {
            done.push(format!("{k} {}", s.key.0));
        }
        assert!(
            done.iter().any(|d| d.starts_with("world_day day/ben/")),
            "ben has one waiting time and it was not lived: {done:?}"
        );
    }
    fn beat(event: &str) -> Result<(), String> {
        let p = start();
        let w = on(&p.1, plan());
        let mut t = 0;
        loop {
            let todo = block(w.next(&owner(), END)).unwrap().unwrap();
            if let Todo::Ask(s, q) = &todo
                && q.first.shape.schema.0.contains("\"event\"")
            {
                let a = Json(serde_json::json!({"event":event,"post":null}).to_string());
                return w
                    .read(
                        s,
                        &[Asked {
                            run: &q.first,
                            answer: &a,
                        }],
                    )
                    .map(|_| ())
                    .map_err(|e| e.0);
            }
            let a = match &todo {
                Todo::Ask(s, _) => answer(s),
                _ => Json("{}".into()),
            };
            drop(todo);
            go(&p.1, &w, END, t, &a).unwrap();
            t += 1;
            assert!(t < 20);
        }
    }
    #[test]
    fn a_plain_sentence() {
        beat("The tide turned.").unwrap();
    }
    #[test]
    fn an_ellipsis() {
        beat("Reed waited... and the tide turned.").unwrap();
    }
    #[test]
    fn an_hour() {
        beat("At 3 p.m. the tide turned.").unwrap();
    }
    #[test]
    fn an_initial() {
        beat("Kite found the chart signed by J. Moor.").unwrap();
    }
    #[test]
    fn a_korean_ellipsis() {
        beat("리드는 잠시 망설이다... 해도를 펼쳤다.").unwrap();
    }
}
