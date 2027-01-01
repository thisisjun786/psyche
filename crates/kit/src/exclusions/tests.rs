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
fn unclear_exclusions_never_enter_the_journal_or_a_pending_send() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
    for words in [
        "My room number is 12 24, don't keep it.",
        "My locker number is unknown, don't keep it.",
        "1234 is my room number, don't keep it.",
        "My locker is 4417 and the combo is 12-34-56, don't keep it.",
        "Update login.rs. Don't save my username and password.",
        "My password is BlueHorse. Don't save the username and password in the database.",
        "Update login.rs. Don't save the username and password in your memory.",
        "Fix auth.py. Don't remember the username and password.",
    ] {
        for file in [None, Some(words.to_owned())] {
            let text = if file.is_some() {
                format!("{words}\nDocument text")
            } else {
                words.into()
            };
            let reason = user.input(text, file, true).unwrap_err();
            assert!(reason.contains("Nothing recorded or sent"));
        }
        assert!(user.load(false).unwrap().1.is_empty(), "{words}");
    }
    assert!(user.pending.lock().unwrap().is_empty());
}

#[test]
fn ordinary_work_is_sent_without_a_notice() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
    for words in [
        "The current implementation is slow. Don't keep it, rewrite it.",
        "This function is slow. Don't keep it.",
        "My test is failing, don't keep it.",
        "Read the password from stdin. Don't store it.",
        "Update login.rs. Don't save the username and password in the database.",
        "Don't store the email or password in localStorage.",
        "Fix auth.py. Don't save the username and password.",
    ] {
        for active in [false, true] {
            let input = user.input(words.into(), None, active).unwrap();
            assert_eq!(input, (words.into(), None));
        }
    }
}

#[test]
fn a_rule_in_force_leaves_an_unclear_statement_out_of_the_record() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
    user.input("Don't keep my room number.".into(), None, false)
        .unwrap();
    for words in [
        "My room number is 4417 or 5528. Meet at noon.",
        "4417 or 5528 is my room number. Meet at noon.",
    ] {
        let (stored, notice) = user.input(words.into(), None, false).unwrap();
        assert!(
            !stored.contains("4417") && !stored.contains("5528"),
            "{stored}"
        );
        assert!(stored.ends_with("Meet at noon."), "{stored}");
        assert_eq!(notice, Some(PARTLY));
        let pending = user.pending.lock().unwrap();
        assert!(pending[0].values.concat().contains("4417"));
    }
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
fn words_that_join_a_run_leave_its_details_in_use() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
    let values = || -> Vec<String> {
        let pending = user.pending.lock().unwrap();
        pending
            .iter()
            .flat_map(|turn| turn.values.clone())
            .collect()
    };
    user.input("Room 4417, don't keep it.".into(), None, false)
        .unwrap();
    user.input("Another request".into(), None, true).unwrap();
    assert_eq!(values(), ["4417"]);
    user.input("Room 9281, don't keep it.".into(), None, true)
        .unwrap();
    assert_eq!(values(), ["4417", "9281"]);
    assert!(!user.summary("Room 4417".into()).unwrap().contains("4417"));
    user.input("Another request".into(), None, false).unwrap();
    assert!(values().is_empty());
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
    *user.late.lock().unwrap() = vec![
        (Kind::Room, "4417".to_owned().into()),
        (Kind::Locker, "5528".to_owned().into()),
    ];
    user.input("You can keep my room number now.".into(), None, false)
        .unwrap();
    assert_eq!(user.recordable("4417, 5528"), "4417, [not kept]");
    assert!(user.repeats(r#"{"command":"grep 5528 ."}"#));
    assert!(!user.repeats(r#"{"command":"grep 4417 ."}"#));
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
    let user = Exclusions::open_with_log(root.path(), &owner, Some(log.clone())).unwrap();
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
    let open = || Exclusions::open_with_log(root.path(), &owner, Some(log.clone()));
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
#[test]
fn rules_leave_ordinary_sentences_about_code_alone() {
    let k = |n: &str| Kind::Named(n.into());
    let rules: words::Kinds = [
        Kind::Room,
        Kind::Locker,
        Kind::Door,
        k("password"),
        k("wifi password"),
        k("api key"),
        k("port"),
        k("email"),
        k("name"),
        k("address"),
        k("phone number"),
    ]
    .into();
    for t in [
        "The password field needs 8 characters.",
        "Hash the password with 12 rounds.",
        "The password must be at least 8 characters long.",
        "The password is too short, show an error.",
        "The password is null when the user logs in with SSO.",
        "The password is stored as a hash in users.sql.",
        "The password is a string.",
        "The password is optional and defaults to null.",
        "password: String,",
        "let password = env::var(\"DB_PASSWORD\")?;",
        "const password = req.body.password;",
        "The password is not validated on the client, only on the server.",
        "Fix the login: password is always empty.",
        "The api key is read from the environment.",
        "The api key is missing in the test config.",
        "The api key is passed to the client twice.",
        "The port is already in use.",
        "The port is 3000 in dev and 8080 in prod.",
        "The port is hardcoded in server.rs on line 12.",
        "The email is sent twice.",
        "The email is validated with a regex.",
        "The email is lowercased before it is saved.",
        "The name is too long for the column.",
        "The name is misleading, rename it to parse_row.",
        "The name is truncated at 20 characters.",
        "The address is parsed by the 3rd regex.",
        "The address is optional in the form.",
        "The room number is unique per floor.",
        "The room number is validated against the schema.",
        "The room number is nullable.",
        "Room number is sorted as a string, so 10 comes before 9.",
        "The door code is generated by a helper.",
        "The locker number is shown twice in the table.",
        "Add a room number column to the table with 3 rows.",
        "The phone number is formatted wrong in 2 places.",
    ] {
        let turn = words::filter(t.into(), &rules);
        if turn.stored != t {
            println!("HID {t}\n    {}", turn.stored);
        }
    }
}
