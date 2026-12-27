//! Exercise the actual plugs in fresh processes without a live model.
use psyche_behavior::{Behavior, Context, Definition};
use psyche_outlets::{
    At, Cancel, Owner,
    outlets::{Cx, HeardIn, Note, OpeningIn, Plug, Seen},
    seat_test::block,
};
use std::{env, process::Command};

const DAY: &str = "PSYCHE_BEHAVIOR_FIXTURE_DAY";

fn emit(day: &str) {
    let owner = Owner::new("harbor", "visitor", "buoy").unwrap();
    let agent = Definition {
        product: "Harbor",
        name: "Buoy",
        voice: "Use nautical terms.",
        duties: "Check sailing routes.",
        method: "Check tides first.",
        needs: &[],
        rules: "Use the current bulletin.",
    };
    let behavior = Behavior::new(owner.clone(), agent, &[]).unwrap();
    let cx = Cx {
        utc_offset_min: None,
        now: At(day.parse().unwrap()),
        deadline: At(u64::MAX),
        cancel: Cancel::default(),
    };
    let opening = OpeningIn {
        owner: owner.clone(),
        session: "voyage".into(),
    };
    let instructions = block(behavior.at(&opening, &cx)).unwrap();
    let context = Context::new(owner.clone(), |_, cx| {
        let text = match cx.now {
            At(0) => "Thursday. Fog. Cautious.",
            At(86_400_000) => "Friday. Clear. Hopeful.",
            _ => panic!("unexpected fixture day"),
        };
        Ok(vec![Note {
            text: text.into(),
            from: vec![],
            seen: Seen::ModelOnly,
        }])
    });
    let input = HeardIn {
        owner,
        session: opening.session,
        words: "What's the bulletin?".into(),
    };
    let notes = block(context.at(&input, &cx)).unwrap();
    assert!(instructions.session.is_empty());
    println!("BEGIN\n{}\nEND\n{}", instructions.fixed, notes[0].text);
}

#[test]
fn fixed_bytes_survive_a_process_restart_and_new_bulletin() {
    if let Ok(day) = env::var(DAY) {
        emit(&day);
        return;
    }
    let run = |day: &str| {
        let output = Command::new(env::current_exe().unwrap())
            .args(["--nocapture", "--test-threads=1"])
            .env(DAY, day)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let first = run("0");
    let next = run("86400000");
    let (old, first_note) = first
        .split_once("BEGIN\n")
        .unwrap()
        .1
        .split_once("\nEND\n")
        .unwrap();
    let (new, next_note) = next
        .split_once("BEGIN\n")
        .unwrap()
        .1
        .split_once("\nEND\n")
        .unwrap();
    assert!(first_note.starts_with("Thursday. Fog. Cautious."));
    assert!(next_note.starts_with("Friday. Clear. Hopeful."));
    assert!(!old.is_empty());
    assert_eq!(old.as_bytes(), new.as_bytes());
}
