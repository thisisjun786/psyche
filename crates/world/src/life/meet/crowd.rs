// SPDX-License-Identifier: AGPL-3.0-only
//! Three or more in one talk: one speaks at a time, nobody is shut out, it ends, and nothing
//! that only one of them may know reaches another.
use super::*;
use psys_outlets::run::Private;
use std::collections::BTreeMap;

/// Kite came to see Reed, and Fern, whom neither has met, came to see Kite.
fn three() -> Encounter {
    let mut e = encounter(Meaning::Sought);
    e.sought_by = Some("kite".into());
    e.joined = vec!["fern".into()];
    e
}

fn gather(s: &Setting, e: &Encounter) -> Life {
    let o = open(s, &Life::default(), AT, e, &[]);
    assert!(o.held);
    fold(
        s,
        &[
            ("tick".into(), AT, tick(vec![e.clone()])),
            ("open".into(), AT, Body::Open(o)),
        ],
    )
}

fn line(text: &str) -> Value {
    json!({"say":text,"does":null,"mentions":[],"leaves":false})
}

fn speaker(s: &Setting, l: &Life) -> Option<AgentId> {
    match due(s, l) {
        Some(Due::Turn { agent, .. }) => Some(agent),
        _ => None,
    }
}

/// Runs a talk to its end. `answer` gives each line from the speaker and its number.
fn talk(s: &Setting, l: &mut Life, mut answer: impl FnMut(&str, u32) -> Value) -> Vec<AgentId> {
    let mut order = vec![];
    while let Some(agent) = speaker(s, l) {
        let n = order.len() as u32 + 1;
        // A restart finds the same speaker.
        assert_eq!(speaker(s, &l.clone()), Some(agent.clone()));
        speak(s, l, answer(&agent, n));
        order.push(agent);
    }
    order
}

fn input(run: &Private) -> Value {
    serde_json::from_str(&run.input).unwrap()
}

#[test]
fn one_speaks_at_a_time_and_nobody_is_shut_out_or_talks_to_themselves() {
    let mut s = setting();
    s.rules.turns = 60;
    // Two of them only call each other, or nobody calls anyone.
    for calls in [true, false] {
        let mut l = gather(&s, &three());
        let order = talk(&s, &mut l, |agent, n| {
            let to = if agent == "kite" { "Reed" } else { "Kite" };
            line(&if calls {
                format!("{to}, tell me about number {n}.")
            } else {
                format!("Number {n}.")
            })
        });
        assert_eq!((order.len(), order[0].as_str()), (60, "kite"));
        assert_eq!(finish(&s, &l).ending, Ending::Limit);
        assert!(order.windows(2).all(|two| two[0] != two[1]), "{order:?}");
        let mut last = BTreeMap::from([("fern", 0), ("kite", 0), ("reed", 0)]);
        for (n, id) in order.iter().enumerate() {
            let waited = n + 1 - last[id.as_str()];
            assert!(waited <= 6, "{id} waited {waited} turns: {order:?}");
            last.insert(id, n + 1);
        }
        for id in last.keys() {
            let turns = order.iter().filter(|by| by == id).count();
            assert!((10..=30).contains(&turns), "{id} {turns}");
        }
        assert!(last.values().all(|n| 60 - n <= 6));
    }
}

#[test]
fn who_is_called_by_name_answers_next() {
    let s = setting();
    for called in ["reed", "fern"] {
        let mut l = gather(&s, &three());
        speak(&s, &mut l, line(&format!("And you, {called}?")));
        assert_eq!(speaker(&s, &l).as_deref(), Some(called));
    }
}

#[test]
fn a_goodbye_gives_everyone_else_one_last_line_and_silence_ends_it_too() {
    let s = setting();
    let mut l = gather(&s, &three());
    let order = talk(&s, &mut l, |agent, n| {
        // Each of them wants the last word, and even a second goodbye opens no new round.
        let mut line = line(&format!("Wait, {agent} has one more thing."));
        line["leaves"] = json!(n >= 4);
        line
    });
    assert_eq!(order.len(), 6);
    let mut end = order[3..].to_vec();
    end.sort();
    assert_eq!(end, ["fern", "kite", "reed"]);
    assert_eq!(finish(&s, &l).ending, Ending::Left);

    // Without a usable line the talk ends once each was asked.
    let mut l = gather(&s, &three());
    let mut asked = vec![];
    while let Some(agent) = speaker(&s, &l) {
        let nothing = give_up(&s, &l, &due(&s, &l).unwrap());
        push(&s, &mut l, &nothing);
        asked.push(agent);
    }
    assert_eq!(asked.len(), 3);
    assert_eq!(finish(&s, &l).ending, Ending::Silent);
}

#[test]
fn a_line_taken_back_leaves_the_rest_of_a_group_talk() {
    let s = setting();
    let mut l = gather(&s, &three());
    let mut bodies = vec![];
    for n in 1..=8 {
        let b = script(&s, &l, &[line(&format!("Number {n}."))]).unwrap();
        push(&s, &mut l, &b);
        bodies.push(b);
    }
    for gone in 0..8 {
        let mut again = gather(&s, &three());
        for (n, body) in bodies.iter().enumerate().filter(|(n, _)| *n != gone) {
            let seq = n as Seq + 3;
            again.apply(&s, &record(seq, "turn", AT, body)).unwrap();
        }
        assert_eq!(again.meeting.as_ref().unwrap().turns.len(), 7, "{gone}");
    }
}

/// Everything each of them alone has, and who may read it.
fn plant(s: &mut Setting, l: &mut Life) -> Minds {
    let mut minds = minds();
    for (seq, id) in [(41, "kite"), (42, "reed"), (43, "fern")] {
        let p = s.cast.iter_mut().find(|p| p.id == id).unwrap();
        p.knows = vec![format!("{id}-brief")];
        p.wants = vec![format!("{id}-want")];
        p.secrets = vec![format!("{id} buried the {id} lantern under the old jetty.")];
        minds = minds.with(id, |voice| voice.perspective = format!("{id}-sheet"));
        let known = Known {
            seq,
            event: seq,
            how: How::TookPart,
            occurred: AT,
            learned: AT,
            place: None,
            with: vec![],
            what: format!("{id}-past"),
        };
        l.known.insert(id.into(), vec![known]);
        minds.remembered.push((id.into(), format!("{id}-memory")));
        for other in ["kite", "reed", "fern"].into_iter().filter(|o| *o != id) {
            let notes = vec![Told {
                at: AT - HOUR,
                told: vec![format!("{id}-told-{other}-alone")],
            }];
            let from = l.told.entry(id.into()).or_default();
            from.insert(other.into(), notes);
        }
    }
    minds
}

const PARTS: [&str; 5] = ["brief", "want", "sheet", "past", "memory"];

/// Nothing of the two others is in what one of them is given.
fn own_only(run: &Private, own: &str) {
    let all = format!("{}\n{}", run.instructions, run.input);
    for id in ["kite", "reed", "fern"] {
        for part in PARTS {
            let marker = format!("{id}-{part}");
            assert!(id == own || !all.contains(&marker), "{own} reads {marker}");
        }
        let secret = format!("{id} lantern");
        assert!(id == own || !all.contains(&secret), "{own} reads {secret}");
    }
    // Not even one's own notes of a talk in private, which the others here did not hear.
    assert!(!all.contains("-alone"), "{all}");
}

#[test]
fn nobody_is_given_what_only_another_has() {
    let mut s = setting();
    let mut l = gather(&s, &three());
    let minds = plant(&mut s, &mut l);
    // Kite and Reed know each other well. Fern is new to both, so all keep their secrets back.
    for (a, b) in [("kite", "reed"), ("reed", "kite")] {
        l.met.insert((a.into(), b.into()));
    }
    let mut seen = std::collections::BTreeSet::new();
    while let Some(agent) = speaker(&s, &l) {
        let step = due(&s, &l).unwrap();
        let runs = ask(&s, &l, &step, &minds).unwrap();
        assert_eq!(runs.iter().count(), 1);
        own_only(&runs.first, &agent);
        let input = input(&runs.first);
        assert!(input.get("secrets").is_none() && input["held_back"] == 1);
        assert!(!runs.first.input.contains("lantern"));
        assert!(input["others"].as_array().unwrap().len() == 2);
        // An offer that one yes would settle for all has no place here.
        let shape = runs.first.shape.schema.0.clone();
        assert!(!shape.contains("\"offer\"") && !shape.contains("\"answer\""));
        seen.insert(agent);
        speak(&s, &mut l, line("The tide turns at noon."));
    }
    assert_eq!(seen.len(), 3);

    // The account is public, and each side belongs to its owner.
    let runs = ask(&s, &l, &due(&s, &l).unwrap(), &minds).unwrap();
    let labels: Vec<_> = runs.iter().map(|run| run.label.as_str()).collect();
    assert_eq!(
        labels,
        ["world_witness", "world_side", "world_side", "world_side"]
    );
    own_only(&runs.first, "nobody");
    for (run, id) in runs.others.iter().zip(["kite", "reed", "fern"]) {
        own_only(run, id);
        assert!(!run.input.contains("lantern"));
    }
}

#[test]
fn a_secret_stays_in_while_one_stranger_listens() {
    let mut s = setting();
    let mut l = gather(&s, &three());
    plant(&mut s, &mut l);
    for (a, b) in [("kite", "reed"), ("reed", "kite")] {
        l.met.insert((a.into(), b.into()));
    }
    let confess = line("All right: kite buried the kite lantern under the old jetty.");
    assert_eq!(speaker(&s, &l).as_deref(), Some("kite"));
    assert!(script(&s, &l, std::slice::from_ref(&confess)).is_err());
    // Once Kite has talked with everyone here, it is Kite's to tell.
    for (a, b) in [("kite", "fern"), ("fern", "kite")] {
        l.met.insert((a.into(), b.into()));
    }
    assert!(script(&s, &l, &[confess]).is_ok());
    let runs = ask(&s, &l, &due(&s, &l).unwrap(), &minds()).unwrap();
    assert!(
        input(&runs.first)["secrets"][0]
            .as_str()
            .unwrap()
            .contains("lantern")
    );
}

#[test]
fn names_stay_hidden_from_each_who_has_not_heard_them() {
    let s = setting();
    let l = gather(&s, &three());
    let runs = ask(&s, &l, &due(&s, &l).unwrap(), &minds()).unwrap();
    let scene = &input(&runs.first)["scene"]["people"];
    // Kite knows Reed from before and has never heard Fern speak.
    let names: Vec<_> = scene
        .as_array()
        .unwrap()
        .iter()
        .map(|p| &p["name"])
        .collect();
    assert_eq!(names, [&json!("kite"), &json!("reed"), &Value::Null]);
}

#[test]
fn everyone_remembers_a_group_talk_and_none_of_it_counts_as_said_in_private() {
    let s = setting();
    let mut l = gather(&s, &three());
    l.known.entry("reed".into()).or_default().push(Known {
        seq: 77,
        event: 77,
        how: How::TookPart,
        occurred: AT - HOUR,
        learned: AT - HOUR,
        place: None,
        with: vec![],
        what: "Mended the net.".into(),
    });
    let order = talk(&s, &mut l, |agent, n| {
        let mut line = line(&format!("Number {n} from {agent}."));
        if agent == "reed" {
            line["mentions"] = json!([77]);
        }
        // Not before all three have spoken.
        line["leaves"] = json!(n >= 7);
        line
    });
    assert!(
        ["fern", "kite", "reed"]
            .iter()
            .all(|id| order.iter().any(|by| by == id))
    );
    // Each account can name the record that Reed spoke about.
    let runs = ask(&s, &l, &due(&s, &l).unwrap(), &Minds::default()).unwrap();
    for run in &runs.others {
        let turns = input(run)["scene"]["turns"].clone();
        let named = |turn: &Value| turn["words"]["mentions"] == json!([77]);
        assert!(turns.as_array().unwrap().iter().any(named), "{turns}");
    }
    let side = json!({"took":null,"told":["I was at the pier."],
        "heard":[{"about":77,"text":"Reed mended a net."}],
        "matters":{"held":[],"new":[]},"spoke":"Like an old friend."});
    let what = json!({"what":"Three people counted at the pier."});
    let close = script(&s, &l, &[what, side.clone(), side.clone(), side]).unwrap();
    let Body::Close(closed) = &close else {
        panic!()
    };
    assert_eq!(closed.joined, ["fern"]);
    assert!(closed.agreed.is_empty() && closed.proposed.is_empty());
    assert!(closed.sides.iter().all(|side| side.spoke.is_none()));
    // What was heard came from who told it, and nobody hears it from themselves.
    let from = |id: &str| {
        let side = closed.sides.iter().find(|side| side.agent == id).unwrap();
        side.heard
            .iter()
            .map(|h| h.from.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        (from("kite"), from("fern")),
        (vec!["reed".into()], vec!["reed".into()])
    );
    assert!(from("reed").is_empty());

    let key = due(&s, &l).unwrap().key();
    let end = record(l.seq + 1, &key, AT, &close);
    l.apply(&s, &end).unwrap();
    assert!(l.meeting.is_none() && l.told.is_empty());
    for id in ["fern", "kite", "reed"] {
        let met: Vec<_> = l.meetings(id).collect();
        assert_eq!((met.len(), met[0].with.len()), (1, 2), "{id}");
    }
    for (a, b) in [
        ("fern", "kite"),
        ("kite", "fern"),
        ("fern", "reed"),
        ("reed", "fern"),
    ] {
        assert!(l.met.contains(&(a.into(), b.into())), "{a} {b}");
    }
    assert_eq!(l.chatted.len(), 3);
    // Whoever keeps the voices hears of all three, now and when it reads the record back.
    let ended = crate::Ended::of(&end).unwrap();
    assert_eq!(ended.scene.agents, ["kite", "reed", "fern"]);
    assert!(ended.spoke.is_empty() && ended.held);
    assert_eq!(l.ended.as_ref().unwrap().agents, ended.scene.agents);
}

#[test]
fn who_talks_with_the_person_by_then_is_left_out_and_the_other_two_go_on() {
    let s = setting();
    let e = three();
    let mut l = fold(&s, &[("tick".into(), AT, tick(vec![e.clone()]))]);
    let o = open(&s, &l, AT, &e, &["fern".into()]);
    assert!(o.held && !o.encounter.group());
    push(&s, &mut l, &Body::Open(o));
    assert!(l.waiting.is_empty());
    let order = talk(&s, &mut l, |_, n| {
        let mut line = say(&format!("Number {n}."));
        line["leaves"] = json!(n == 4);
        line
    });
    assert_eq!(order, ["kite", "reed", "kite", "reed", "kite"]);
}

#[test]
fn a_talk_between_two_is_recorded_as_it_always_was() {
    let s = setting();
    let mut l = start(&s);
    let open = serde_json::to_string(&l.meeting.as_ref().unwrap().open).unwrap();
    assert!(!open.contains("joined"), "{open}");
    while speaker(&s, &l).is_some() {
        let nothing = give_up(&s, &l, &due(&s, &l).unwrap());
        push(&s, &mut l, &nothing);
    }
    let close = serde_json::to_string(&finish(&s, &l)).unwrap();
    assert!(!close.contains("joined"), "{close}");
    // A record from before has no such field.
    let old: Encounter = serde_json::from_value(json!({"place":"pier",
        "agents":["kite","reed"],"why":"sought","sought_by":null}))
    .unwrap();
    assert!(!old.group() && old.people().count() == 2);
}
