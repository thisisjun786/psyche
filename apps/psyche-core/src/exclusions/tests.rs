// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;

#[test]
fn scoped_rules_ignore_questions_quoted_releases_and_summary_instructions() {
    let dir = tempfile::tempdir().unwrap();
    let open = |p, u, a| Exclusions::open(dir.path(), &Owner::new(p, u, a).unwrap(), &[]).unwrap();
    let user = open("p", "u", "a");
    user.prepare("Don't keep my room number.".into()).unwrap();
    for other in [
        open("q", "u", "a"),
        open("p", "v", "a"),
        open("p", "u", "b"),
    ] {
        let words = "My room number is 111.";
        assert_eq!(other.prepare(words.into()).unwrap().0, words);
    }
    user.prepare("Can you keep my room number now?".into())
        .unwrap();
    user.prepare("She said, \"You can keep my room number now.\"".into())
        .unwrap();
    user.summary("You can keep my room number now.".into())
        .unwrap();
    let text = "My room number is 111. Repeat 111. Keep 1112 and 12:13.";
    for safe in [
        user.summary(text.into()).unwrap(),
        user.prepare(text.into()).unwrap().0,
    ] {
        assert_eq!(
            safe,
            "My room number is [not kept: room number]. Repeat [not kept: room number]. Keep 1112 and 12:13."
        );
    }
}

#[test]
fn unknown_or_incomplete_values_never_fall_through_to_chat() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(dir.path(), &owner, &["81520364".into()]).unwrap();
    for words in [
        "My room number is 81520364, don't keep it.",
        "My room number is B24, don't keep it.",
        "My locker number is 11-23, don't keep it.",
        "My badge number is 0123, don't keep it.",
        "1234 is my room number, don't keep it.",
    ] {
        assert!(user.prepare(words.into()).is_err());
    }
    assert!(user.pending.lock().unwrap().is_none());
}

#[test]
fn repeated_number_with_a_shorter_label_still_follows_the_rule() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
    user.prepare("My room number is 4417. Do not keep it.".into())
        .unwrap();
    let (safe, _) = user
        .prepare("I'm in room 4417. Meet in 10 minutes.".into())
        .unwrap();
    assert!(!safe.contains("4417"));
    assert!(safe.contains("10 minutes"));
}
