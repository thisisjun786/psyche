// SPDX-License-Identifier: AGPL-3.0-only
use super::{secret_tool::Tool, *};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

const KEY: &str = r#"test-only"key\0123"#;

#[test]
fn names_and_references_agree_and_reject_what_a_client_could_misread() {
    let short = Entry::parse("research").unwrap();
    assert_eq!(short, Entry::parse("psyche/research").unwrap());
    assert_eq!(short, Entry::for_account("research").unwrap());
    assert_eq!(short.reference(), "RIYA_KEYCHAIN:psyche/research");
    for reference in [
        "RIYA_KEYCHAIN:research",
        "riya-keychain:psyche/research",
        "RIYA_KEYCHAIN:psyche/research",
    ] {
        assert_eq!(Entry::from_reference(reference), Some(Ok(short.clone())));
    }
    let nested = Entry::for_account("team/research").unwrap();
    assert_eq!(
        Entry::from_reference(&nested.reference()),
        Some(Ok(nested.clone()))
    );
    for other in ["RIYA_FILE:/private", "sk-plain", "keychain:research"] {
        assert_eq!(Entry::from_reference(other), None);
    }
    for name in [
        "", " ", "/a", "a/", "-a", "a/--help", "-s/a", "a\nb", "a/\0",
    ] {
        assert_eq!(Entry::parse(name), Err(KeychainError::Name), "{name:?}");
    }
    assert_eq!(
        Entry::parse(&"a".repeat(256)),
        Err(KeychainError::Name),
        "length"
    );
}

#[test]
fn only_keys_that_a_host_can_mask_and_send_are_usable() {
    assert_eq!(usable("12345678"), Ok("12345678"));
    assert_eq!(usable("12345678\r\n"), Ok("12345678"));
    for key in ["", "1234567", "1234 5678", "12345678\n\n", "12345678é"] {
        assert_eq!(usable(key), Err(KeychainError::Key), "{key:?}");
    }
    assert_eq!(usable(&"k".repeat(LONGEST + 1)), Err(KeychainError::Key));
}

/// A link to the shared script beside its own store. The test sets no process
/// variable, and writes no program that a parallel test could still hold open.
fn tool(store: &Path) -> Tool {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/secret-tool/secret-tool"
    );
    let program = store.join("secret-tool");
    std::os::unix::fs::symlink(script, &program).unwrap();
    Tool {
        program,
        limit: Duration::from_secs(10),
    }
}

#[test]
fn secret_tool_round_trips_without_the_key_in_its_arguments() {
    let store = tempfile::tempdir().unwrap();
    let tool = tool(store.path());
    assert_eq!(tool.get("psyche", "one"), Err(KeychainError::Missing));
    assert_eq!(tool.delete("psyche", "one"), Err(KeychainError::Missing));
    tool.set("psyche", "one", "an-earlier-key").unwrap();
    tool.set("psyche", "one", KEY).unwrap();
    assert_eq!(tool.get("psyche", "one").unwrap(), KEY.as_bytes());
    assert_eq!(tool.get("psyche", "two"), Err(KeychainError::Missing));
    tool.delete("psyche", "one").unwrap();
    assert_eq!(tool.get("psyche", "one"), Err(KeychainError::Missing));
    let arguments = fs::read_to_string(store.path().join("arguments")).unwrap();
    assert!(arguments.contains("lookup service psyche account one"));
    assert!(!arguments.contains(KEY) && !arguments.contains("an-earlier-key"));
}

#[test]
fn a_headless_or_silent_secret_service_fails_without_hanging() {
    let store = tempfile::tempdir().unwrap();
    let mut tool = tool(store.path());
    fs::write(store.path().join("mode"), "headless\n").unwrap();
    assert_eq!(tool.get("psyche", "one"), Err(KeychainError::Unavailable));
    assert_eq!(
        tool.set("psyche", "one", KEY),
        Err(KeychainError::Unavailable)
    );
    fs::write(store.path().join("mode"), "waiting\n").unwrap();
    tool.limit = Duration::from_millis(300);
    let start = Instant::now();
    assert_eq!(tool.get("psyche", "one"), Err(KeychainError::Unavailable));
    assert!(start.elapsed() < Duration::from_secs(10));
    tool.program = store.path().join("absent");
    assert_eq!(tool.get("psyche", "one"), Err(KeychainError::Unavailable));
}

/// Removes the entry even when an assertion fails.
#[cfg(target_os = "macos")]
struct Cleanup(Entry);

#[cfg(target_os = "macos")]
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = self.0.delete();
    }
}

#[test]
#[cfg(target_os = "macos")]
#[ignore = "writes and removes one entry in the unlocked login keychain"]
fn the_macos_keychain_round_trips_and_leaves_nothing() {
    let name = format!("psyche-test-{}/roundtrip", std::process::id());
    let entry = Cleanup(Entry::parse(&name).unwrap());
    assert_eq!(entry.0.key(), Err(KeychainError::Missing));
    let (service, account) = name.split_once('/').unwrap();
    assert!(!listed(service, account));
    entry.0.set("an-earlier-key").unwrap();
    assert!(listed(service, account));
    assert_eq!(entry.0.key().as_deref(), Ok("an-earlier-key"));
    entry.0.set(KEY).unwrap();
    assert_eq!(entry.0.key().as_deref(), Ok(KEY));
    // A fresh read, past the copy this process keeps.
    entry.0.forget();
    assert_eq!(entry.0.key().as_deref(), Ok(KEY));
    entry.0.delete().unwrap();
    assert_eq!(entry.0.key(), Err(KeychainError::Missing));
    assert_eq!(entry.0.delete(), Err(KeychainError::Missing));
}

#[test]
fn an_item_nobody_stored_is_not_listed_even_while_the_keychain_is_asked() {
    assert!(!listed("psyche-test-only", "never-stored"));
    let _asking = asking();
    assert!(!listed("psyche-test-only", "never-stored"));
}

#[test]
fn a_known_key_is_found_while_someone_waits_for_the_keychain() {
    let entry = Entry::parse("psyche-test-only/known-while-asking").unwrap();
    read().insert(entry.clone(), KEY.into());
    let asking = asking();
    let found = entry.clone();
    let other = Entry::parse("psyche-test-only/other").unwrap();
    let (send, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || send.send((found.key(), other.known())));
    let answer = answer.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(answer, (Ok(KEY.into()), None));
    drop(asking);
    entry.forget();
}
