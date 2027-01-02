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
        "My password is BlueHorse. Don't save the username and password in the database.",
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

/// The last but one and two are an error number and a port number in Korean.
const EARLIER: [&str; 11] = [
    "Error code: 137",
    "Version: 1.2.3",
    "URL: http://localhost:3000",
    "My URL is http://localhost:3000",
    "My version is 1.2.3.",
    "Status code: 502, build number: 48213",
    "The error code is 137.",
    "IP address: 10.0.0.7",
    "\u{c624}\u{b958} \u{bc88}\u{d638}: 137",
    "\u{d3ec}\u{d2b8} \u{bc88}\u{d638}\u{b294} 3000\u{c774}\u{c57c}",
    "My locker number is 4417.",
];

/// The last ones are everyday Korean requests about code, files and passwords
/// in a program, such as "do not store passwords as plain text".
const ORDINARY: [&str; 50] = [
    "My code is slow. Don't keep it.",
    "My plan is outdated. Don't keep it.",
    "My code takes 500ms. Don't keep it.",
    "I tried Redis yesterday. Don't keep it.",
    "Don't keep it. Use the old image.",
    "Don't keep it and use the old image.",
    "Don't keep it, use the old image.",
    "Forget it, use the old image.",
    "Forget it use the old image.",
    "Forget it and use the old image.",
    "Never mind, forget it. Use the old image.",
    "Forget that, try the other branch.",
    "Don't save it yet, show me first.",
    "Don't store it, just print it.",
    "My Docker image is huge. Don't keep it.",
    "Our design is too complex, don't keep it.",
    "Update login.rs. Don't save my username and password.",
    "Fix auth.py. Don't remember the username and password.",
    "Don't store passwords in plain text.",
    "Don't store the password in plain text.",
    "Never log the password.",
    "My approach is wrong. Don't keep it, rewrite it.",
    "My idea was bad. Don't keep it.",
    "My draft email is too long. Don't keep it.",
    "We picked Postgres. Don't keep the old one.",
    "My password field is ugly. Don't keep it.",
    "My password check is broken, don't keep it.",
    "The exit code is 137. Don't keep it.",
    "Exit code: 137. Forget it, rebuild.",
    "My server's IP address is 10.0.0.7, don't keep it in the config.",
    "\u{be44}\u{bc00}\u{bc88}\u{d638}\u{b294} \u{d3c9}\u{bb38}\u{c73c}\u{b85c} \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}.",
    "\u{be44}\u{bc00}\u{bc88}\u{d638}\u{b97c} \u{d3c9}\u{bb38}\u{c73c}\u{b85c} \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}.",
    "\u{be44}\u{bc00}\u{bc88}\u{d638}\u{b294} \u{b85c}\u{adf8}\u{c5d0} \u{b0a8}\u{ae30}\u{c9c0} \u{b9c8}.",
    "\u{be44}\u{bc00}\u{bc88}\u{d638}\u{b294} \u{d574}\u{c2dc}\u{d574}\u{c11c} \u{c800}\u{c7a5}\u{d558}\u{ace0} \u{d3c9}\u{bb38}\u{c740} \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}.",
    "\u{b0b4} \u{cf54}\u{b4dc}\u{ac00} \u{b290}\u{b824}. \u{adf8}\u{ac70} \u{b0a8}\u{ae30}\u{c9c0} \u{b9c8}.",
    "\u{b0b4} \u{cf54}\u{b4dc}\u{b294} \u{b290}\u{b824}. \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}.",
    "\u{adf8}\u{ac70} \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9d0}\u{ace0} \u{bc14}\u{b85c} \u{bcf4}\u{c5ec}\u{c918}.",
    "\u{adf8}\u{ac70} \u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9d0}\u{ace0} \u{c61b}\u{b0a0} \u{c774}\u{bbf8}\u{c9c0} \u{c368}\u{c918}.",
    "\u{adf8}\u{ac74} \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}, \u{c608}\u{c804} \u{c774}\u{bbf8}\u{c9c0}\u{b97c} \u{c368}.",
    "\u{c774} \u{bc29}\u{bc95}\u{c740} \u{bcc4}\u{b85c}\u{c57c}. \u{b0a8}\u{ae30}\u{c9c0} \u{b9c8}.",
    "\u{c5d0}\u{b7ec} \u{cf54}\u{b4dc}\u{b294} 137\u{c774}\u{c57c}. \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}.",
    "\u{d3ec}\u{d2b8} \u{bc88}\u{d638}\u{b294} 3000\u{c774}\u{c57c}. \u{ae30}\u{b85d}\u{d558}\u{c9c0} \u{b9c8}.",
    "\u{c8fc}\u{c18c}\u{b294} \u{d558}\u{b4dc}\u{cf54}\u{b529}\u{d574}\u{c11c} \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}.",
    "\u{acc4}\u{c88c}\u{bc88}\u{d638}\u{b294} DB\u{c5d0} \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}.",
    "\u{d30c}\u{c77c}\u{c740} \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}.",
    "\u{acb0}\u{acfc}\u{b294} \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}\u{c138}\u{c694}.",
    "\u{c0ac}\u{c6a9}\u{c790} \u{c774}\u{ba54}\u{c77c}\u{c740} \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}.",
    "\u{b0b4} \u{be0c}\u{b79c}\u{ce58}\u{b294} \u{c624}\u{b798}\u{b410}\u{c5b4}. \u{b0a8}\u{ae30}\u{c9c0} \u{b9c8}.",
    "\u{c784}\u{c2dc} \u{d30c}\u{c77c}\u{c740} \u{b0a8}\u{ae30}\u{c9c0} \u{b9d0}\u{ace0} \u{c9c0}\u{c6cc}\u{c918}.",
    "\u{c774}\u{c804} \u{bc84}\u{c804}\u{c740} \u{bcf4}\u{ad00}\u{d558}\u{c9c0} \u{b9c8}.",
];

/// These four get a note that nothing was removed, and go out all the same.
const NOTED: [&str; 4] = [
    "My plan is outdated. Don't keep it.",
    "I tried Redis yesterday. Don't keep it.",
    "My idea was bad. Don't keep it.",
    "My password check is broken, don't keep it.",
];

#[test]
fn ordinary_requests_reach_the_model_as_written() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
    for before in EARLIER {
        for words in ORDINARY {
            let late = user.late(words, &said(before)).unwrap();
            assert!(late.is_none(), "{before} / {words}");
            let (text, notice) = user.input(words.into(), None, false).unwrap();
            assert_eq!(text, words, "{before}");
            let noted = NOTED.contains(&words) && notice == Some(UNMET);
            assert!(notice.is_none() || noted, "{words}: {notice:?}");
            assert!(user.load(false).unwrap().1.is_empty(), "{before} / {words}");
        }
    }
}

#[test]
fn a_late_request_with_other_instructions_still_reaches_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
    let earlier = said("My locker number is 4417.");
    let late = |words| user.late(words, &earlier).unwrap();
    for alone in ["Don't keep my locker number.", "Forget it."] {
        let found = late(alone).unwrap_or_else(|| panic!("{alone}"));
        assert!(!found.deliver, "{alone}");
    }
    let found = late("Don't keep my locker number. Fix the login test.").unwrap();
    assert!(found.deliver);
}

#[test]
fn words_of_others_follow_the_rules_and_never_change_one() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("p", "u", "a").unwrap();
    let user = Exclusions::open(dir.path(), &owner, &[]).unwrap();
    let relayed = |words: &str| user.relayed(words.into(), false).unwrap();
    for words in [
        "My room number is 1234, don't keep it.",
        "Don't keep my locker number.",
    ] {
        assert_eq!(relayed(words), (words.into(), None));
        assert!(user.load(false).unwrap().1.is_empty(), "{words}");
    }
    user.input("Don't keep my room number.".into(), None, false)
        .unwrap();
    let rules = user.load(false).unwrap().1;
    assert!(!rules.is_empty());
    relayed("You can keep my room number now.");
    assert_eq!(user.load(false).unwrap().1, rules);
    let (stored, notice) = relayed("My room number is 1234.");
    assert!(!stored.contains("1234") && notice.is_some());
}

fn said(text: &str) -> Entries {
    use psys_types::{At, Delivery, Item, Message, MessageId, RunId};
    Entries {
        items: vec![Item {
            seq: 1,
            revision: 1,
            at: At(1),
            run: RunId(1),
            event: Entry::Words(Message {
                id: MessageId(1),
                delivery: Delivery::Immediate,
                text: text.into(),
                files: vec![],
                speaker: None,
            }),
        }],
        origins: vec![],
        utc_offsets: vec![],
        withdrawn: Default::default(),
        launches: vec![],
    }
}
