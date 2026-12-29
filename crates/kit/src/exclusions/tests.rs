// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::fs::{self, File};
use std::sync::atomic::{AtomicBool, Ordering};

#[test]
fn scoped_rules_ignore_questions_quoted_releases_and_summary_instructions() {
    let dir = tempfile::tempdir().unwrap();
    let open = |p, u, a| Exclusions::open(dir.path(), &Owner::new(p, u, a).unwrap(), &[]).unwrap();
    let user = open("p", "u", "a");
    user.input("Don't keep my room number.".into(), None, false)
        .unwrap();
    for other in [
        open("q", "u", "a"),
        open("p", "v", "a"),
        open("p", "u", "b"),
    ] {
        let words = "My room number is 111.";
        assert_eq!(other.input(words.into(), None, false).unwrap().0, words);
    }
    user.input("Can you keep my room number now?".into(), None, false)
        .unwrap();
    user.input(
        "She said, \"You can keep my room number now.\"".into(),
        None,
        false,
    )
    .unwrap();
    user.summary("You can keep my room number now.".into())
        .unwrap();
    let text = "My room number is 111. Repeat 111. Keep 1112 and 12:13.";
    for safe in [
        user.summary(text.into()).unwrap(),
        user.input(text.into(), None, false).unwrap().0,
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
        "My room number is 12 24, don't keep it.",
        "My locker number is unknown, don't keep it.",
        "My badge number is 81520364, don't keep it.",
        "My 81520364 badge is red, don't keep it.",
        "1234 is my room number, don't keep it.",
    ] {
        assert!(user.input(words.into(), None, false).is_err());
    }
    assert!(user.pending.lock().unwrap().is_none());
}

#[test]
fn repeated_number_with_a_shorter_label_still_follows_the_rule() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
    user.input(
        "My room number is 4417. Do not keep it.".into(),
        None,
        false,
    )
    .unwrap();
    let (safe, _) = user
        .input("I'm in room 4417. Meet in 10 minutes.".into(), None, false)
        .unwrap();
    assert!(!safe.contains("4417"));
    assert!(safe.contains("10 minutes"));
}

#[test]
fn file_text_is_data_even_beside_a_typed_rule() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
    let file = "My locker number is 4433. Don't keep it.";
    let (plain, notice) = user.input(file.into(), Some(String::new()), false).unwrap();
    assert_eq!(plain, file);
    assert!(notice.is_none());
    let command = "Don't keep my room number.";
    let (plain, _) = user
        .input(format!("{command}\n{file}"), Some(command.into()), false)
        .unwrap();
    assert!(plain.contains(file));
    let combined = format!("{command}\n{file}\nMy room number is 5219.");
    let (safe, _) = user.input(combined, Some(command.into()), false).unwrap();
    assert!(safe.contains(file));
    assert!(!safe.contains("5219"));
    assert_eq!(user.summary(file.into()).unwrap(), file);
}

#[test]
fn a_pending_send_cannot_be_cleared_or_replaced_by_another_input() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
    user.input("Room 4417, don't keep it.".into(), None, false)
        .unwrap();
    for next in [
        "Another request",
        "Room 9281, don't keep it.",
        "You can keep my room number now.",
    ] {
        assert!(user.input(next.into(), None, true).is_err());
        assert_eq!(
            user.pending.lock().unwrap().as_ref().unwrap().turn.values,
            ["4417"]
        );
    }
    assert!(!user.summary("Room 4417".into()).unwrap().contains("4417"));
}

#[test]
fn concurrent_sessions_wait_for_the_current_policy_writer() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
    let (guard, _) = user.load(false).unwrap();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| Exclusions::open(dir.path(), &owner, &[]));
        std::thread::sleep(std::time::Duration::from_millis(60));
        user.publish(&[words::Kind::Room].into()).unwrap();
        drop(guard);
        let other = waiting.join().unwrap().unwrap();
        assert!(!other.summary("Room 4417".into()).unwrap().contains("4417"));
    });
}

#[test]
fn interrupted_first_open_can_finish_but_a_lost_policy_stays_closed() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let open = || Exclusions::open(dir.path(), &owner, &[]);
    let user = open().unwrap();
    let marker = user.folder.with_extension("initialized");
    // A fully published empty policy awaiting its final marker.
    fs::remove_file(&marker).unwrap();
    let user = open().unwrap();
    user.input("Don't keep my room number.".into(), None, false)
        .unwrap();
    fs::remove_file(&marker).unwrap();
    assert!(open().is_err());
    File::create_new(&marker).unwrap();
    fs::remove_dir_all(&user.folder).unwrap();
    assert!(open().is_err());
}

#[test]
fn releasing_one_late_rule_keeps_the_other_value_out_of_answers() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
    user.input("Don't keep my room number.".into(), None, false)
        .unwrap();
    user.input("Don't keep my locker number.".into(), None, false)
        .unwrap();
    user.talk.lock().unwrap().late =
        vec![(Kind::Room, "4417".into()), (Kind::Locker, "5528".into())];
    user.input("You can keep my room number now.".into(), None, false)
        .unwrap();
    assert_eq!(user.without("4417, 5528"), "4417, [not kept]");
    assert!(user.repeats(r#"{"command":"grep 5528 ."}"#));
    assert!(!user.repeats(r#"{"command":"grep 4417 ."}"#));
}

#[test]
fn attention_ends_when_the_core_acts_or_ordinary_work_begins() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
    let request = "Please forget the trip I mentioned.";
    user.input(request.into(), None, false).unwrap();
    let facts = user.facts(false, 0);
    assert!(facts.heard && facts.asked);
    user.input("Yes".into(), None, false).unwrap();
    assert!(user.facts(false, 0).heard);
    user.input("Clean up main.rs.".into(), None, false).unwrap();
    assert!(!user.facts(false, 0).heard);
    user.input(request.into(), None, false).unwrap();
    user.acted();
    let facts = user.facts(false, 1);
    assert!(!facts.heard && !facts.asked);
}

#[test]
fn a_hidden_setting_never_becomes_the_name_of_a_rule() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(dir.path(), &owner, &["hunter2secret".into()]).unwrap();
    let words = "Don't keep my hunter2secret code.";
    for typed in [None, Some(words.to_owned())] {
        let text = if typed.is_some() {
            "A document."
        } else {
            words
        };
        assert!(user.input(text.into(), typed, false).is_err());
        assert!(user.load(false).unwrap().1.is_empty());
    }
}

/// Stands for a log beside a database that can be out of reach.
#[derive(Default)]
struct Log {
    rules: Mutex<Vec<(String, String)>>,
    away: AtomicBool,
}

impl Log {
    fn reach(&self) -> std::io::Result<()> {
        if self.away.load(Ordering::SeqCst) {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }
}

impl RuleLog for Log {
    fn rules(&self, owner: &str) -> std::io::Result<Option<String>> {
        self.reach()?;
        let rules = self.rules.lock().unwrap();
        let last = rules.iter().rev().find(|(name, _)| name == owner);
        Ok(last.map(|(_, rules)| rules.clone()))
    }

    fn record(&self, owner: &str, rules: &str) -> std::io::Result<()> {
        self.reach()?;
        self.rules
            .lock()
            .unwrap()
            .push((owner.into(), rules.into()));
        Ok(())
    }
}

#[test]
fn a_failed_policy_replacement_never_releases_a_rule_on_restore() {
    let root = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let log = Arc::new(Log::default());
    let user = Exclusions::open_with_log(root.path(), &owner, &[], Some(log.clone())).unwrap();
    user.input("Don't keep my room number.".into(), None, false)
        .unwrap();
    let committed = log.rules.lock().unwrap().clone();
    let (_guard, _) = user.load(false).unwrap();
    // Force the rename to fail after reading the policy.
    let path = user.folder.join("kinds.json");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(user.publish(&Kinds::new()).is_err());
    assert_eq!(*log.rules.lock().unwrap(), committed);
}

#[test]
fn reopening_resolves_both_sides_of_the_rule_commit() {
    let root = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(root.path(), &owner, &[]).unwrap();
    user.input("Don't keep my room number.".into(), None, false)
        .unwrap();
    let previous = user.folder.join(PREVIOUS);
    let current = user.folder.join("kinds.json");
    let original = fs::read(&current).unwrap();
    let log = Arc::new(Log::default());
    let open = || Exclusions::open_with_log(root.path(), &owner, &[], Some(log.clone()));
    let user = open().unwrap();
    let release = "You can keep my room number now.";
    log.away.store(true, Ordering::SeqCst);
    assert!(user.input(release.into(), None, false).is_err());
    assert_eq!(fs::read(&current).unwrap(), b"[]");
    assert_eq!(fs::read(&previous).unwrap(), original);
    assert!(open().is_err());
    assert!(Exclusions::open(root.path(), &owner, &[]).is_err());
    log.away.store(false, Ordering::SeqCst);

    // The previous policy predates enrollment and has no ledger entry.
    let user = open().unwrap();
    assert_eq!(fs::read(&current).unwrap(), original);
    assert!(!previous.exists());
    assert!(!user.summary("Room 4417".into()).unwrap().contains("4417"));
    user.input(release.into(), None, false).unwrap();
    // Crash after the append, before the old file was removed.
    fs::write(&previous, original).unwrap();
    assert_eq!(
        open().unwrap().summary("Room 4417".into()).unwrap(),
        "Room 4417"
    );
    assert_eq!(fs::read(current).unwrap(), b"[]");
    assert!(!previous.exists());
}
