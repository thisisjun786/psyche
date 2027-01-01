// SPDX-License-Identifier: AGPL-3.0-only
use psys::controller::Controller;
use psys::protocol::{Event, QuestionReason, Request, When};

fn ready(resumed: bool) -> Controller {
    let mut controller = Controller::default();
    controller.observe(&Event::Ready {
        version: 1,
        session: "s1".into(),
        resumed,
    });
    controller
}

fn accepted(id: u64, run: &str) -> Event {
    Event::Accepted {
        id,
        run: run.into(),
        message: format!("m{id}"),
    }
}

fn prompt(id: u64) -> Request {
    Request::Prompt {
        id,
        text: "Read the guide.".into(),
        files: Vec::new(),
        speaker: None,
    }
}

fn words(id: u64, run: &str, when: When) -> Request {
    Request::Words {
        id,
        run: run.into(),
        when,
        text: "Focus on setup.".into(),
        files: Vec::new(),
        speaker: None,
    }
}

fn stop(id: u64, run: &str) -> Request {
    Request::Stop {
        id,
        run: run.into(),
    }
}

#[test]
fn only_the_live_run_accepts_words_and_stop() {
    let mut controller = ready(false);
    controller.check(&Request::Close { id: 1 }).unwrap();
    assert!(controller.check(&words(2, "r1", When::Follow)).is_err());
    controller.check(&prompt(3)).unwrap();
    controller.observe(&accepted(3, "r1"));

    assert!(controller.check(&prompt(4)).is_err());
    assert!(controller.check(&Request::Close { id: 5 }).is_err());
    assert!(controller.check(&words(6, "r2", When::Interrupt)).is_err());
    assert!(controller.check(&stop(7, "r2")).is_err());
    controller.check(&words(8, "r1", When::Interrupt)).unwrap();
    controller.check(&words(9, "r1", When::Follow)).unwrap();
    controller.check(&stop(10, "r1")).unwrap();
    controller.observe(&Event::StillRunning {
        id: 10,
        run: "r1".into(),
        calls: vec!["c1".into()],
    });
    assert!(controller.check(&prompt(11)).is_err());
    assert!(controller.check(&Request::Close { id: 12 }).is_err());

    controller.observe(&Event::Done {
        seq: 1,
        run: "r1".into(),
        answer: "Finished.".into(),
    });
    assert!(controller.check(&words(13, "r1", When::Interrupt)).is_err());
    controller.check(&Request::Close { id: 14 }).unwrap();
}

#[test]
fn words_that_open_a_run_before_the_last_end_leave_it_live() {
    let mut controller = ready(false);
    controller.observe(&accepted(1, "r1"));
    controller.observe(&FIRST.open(1));
    controller.observe(&accepted(2, "r2"));
    assert!(controller.check(&FIRST.decision(3, true)).is_err());
    controller.observe(&Event::Done {
        seq: 2,
        run: "r1".into(),
        answer: "Finished.".into(),
    });

    controller.check(&stop(4, "r2")).unwrap();
    controller.check(&words(5, "r2", When::Interrupt)).unwrap();
    assert!(controller.check(&prompt(6)).is_err());
}

#[derive(Clone, Copy)]
struct Question {
    run: &'static str,
    act: u64,
    revision: u64,
    permission: &'static str,
}

const FIRST: Question = Question {
    run: "r1",
    act: 2,
    revision: 1,
    permission: "p1",
};

impl Question {
    fn open(self, seq: u64) -> Event {
        Event::Permission {
            seq,
            reason: QuestionReason::Permission,
            proposed: seq,
            run: self.run.into(),
            act: self.act,
            revision: self.revision,
            permission: self.permission.into(),
            call: format!("c{}", self.act),
            tool: "write".into(),
            arguments: r#"{"file":"notes.txt"}"#.into(),
            reversible: false,
        }
    }

    fn close(self, seq: u64) -> Event {
        Event::PermissionClosed {
            seq,
            run: self.run.into(),
            act: self.act,
            revision: self.revision,
            permission: self.permission.into(),
        }
    }

    fn decision(self, id: u64, allow: bool) -> Request {
        Request::Decision {
            id,
            run: self.run.into(),
            act: self.act,
            revision: self.revision,
            permission: self.permission.into(),
            allow,
            refusal_reason: None,
        }
    }
}

#[test]
fn a_decision_requires_an_exact_open_question() {
    let mut controller = ready(false);
    controller.observe(&accepted(1, "r1"));
    assert!(controller.check(&FIRST.decision(2, true)).is_err());
    controller.observe(&FIRST.open(1));
    let other = Question {
        act: 3,
        permission: "p2",
        ..FIRST
    };
    controller.observe(&other.open(2));
    for request in [
        Question { run: "r2", ..FIRST }.decision(3, true),
        Question { act: 3, ..FIRST }.decision(4, true),
        Question {
            revision: 2,
            ..FIRST
        }
        .decision(5, true),
        Question {
            permission: "forged",
            ..FIRST
        }
        .decision(6, false),
        Question {
            permission: "p2",
            ..FIRST
        }
        .decision(7, true),
    ] {
        assert!(controller.check(&request).is_err(), "{request:?}");
    }

    controller.check(&FIRST.decision(8, true)).unwrap();
    controller.observe(&Event::Decision {
        id: 8,
        taken: true,
        refusal_reason: None,
    });
    controller.observe(&FIRST.close(3));
    assert!(controller.check(&FIRST.decision(9, true)).is_err());
    controller.check(&other.decision(10, false)).unwrap();
    assert!(controller.check(&prompt(11)).is_err());
}

#[test]
fn resumed_permission_restores_the_run_without_accepted() {
    let mut controller = ready(true);
    controller.observe(&FIRST.open(20));
    assert!(controller.check(&prompt(1)).is_err());
    assert!(controller.check(&Request::Close { id: 2 }).is_err());
    controller.check(&FIRST.decision(3, false)).unwrap();
    controller.observe(&FIRST.close(21));
    assert!(controller.check(&FIRST.decision(4, true)).is_err());
    controller.check(&words(5, "r1", When::Follow)).unwrap();
}

#[test]
fn late_events_from_a_stopped_run_cannot_affect_reused_numbers() {
    let mut controller = ready(false);
    controller.observe(&accepted(1, "r1"));
    controller.observe(&FIRST.open(1));
    controller.check(&stop(2, "r1")).unwrap();
    controller.observe(&Event::Stopped {
        seq: 2,
        run: "r1".into(),
    });
    assert!(controller.check(&FIRST.decision(3, true)).is_err());

    controller.check(&prompt(4)).unwrap();
    controller.observe(&accepted(4, "r2"));
    let current = Question { run: "r2", ..FIRST };
    assert!(controller.check(&current.decision(5, true)).is_err());
    controller.observe(&current.open(3));
    assert!(controller.check(&FIRST.decision(6, true)).is_err());
    controller.check(&current.decision(7, true)).unwrap();

    controller.observe(&FIRST.close(4));
    controller.check(&current.decision(8, true)).unwrap();
    let late = Question {
        act: 4,
        permission: "p4",
        ..FIRST
    };
    controller.observe(&late.open(5));
    assert!(controller.check(&late.decision(9, true)).is_err());
    controller.check(&current.decision(10, true)).unwrap();
    controller.observe(&Event::Stopped {
        seq: 6,
        run: "r1".into(),
    });
    assert!(controller.check(&prompt(11)).is_err());
    controller.check(&current.decision(12, true)).unwrap();
}

#[test]
fn a_prompt_joins_a_run_that_psyche_started_by_itself() {
    let mut controller = ready(false);
    controller.observe(&accepted(0, "r1"));
    let Request::Words { id, run, when, .. } = controller.joined(prompt(4)) else {
        panic!("the prompt would be refused");
    };
    assert_eq!((id, run.as_str(), when), (4, "r1", When::Interrupt));

    // A run that someone asked for still takes only words.
    let mut controller = ready(false);
    controller.observe(&accepted(1, "r1"));
    assert_eq!(controller.joined(prompt(4)), prompt(4));
}
