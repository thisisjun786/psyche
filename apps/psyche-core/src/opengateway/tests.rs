// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::os::unix::fs::PermissionsExt;

const VALUE: &str = "opengateway-key-0001";

fn open(set: &[(&str, &str)]) -> Result<Option<OpenGateway>, String> {
    let find = |name: &str| {
        let found = set.iter().find(|(key, _)| *key == name);
        found.map(|(_, value)| value.into())
    };
    read(find, &|| Ok("from-keychain".into()))
}

#[test]
fn a_key_comes_from_a_setting_then_the_file_then_an_allowed_keychain() {
    let home = tempfile::tempdir().unwrap();
    let at = ("HOME", home.path().to_str().unwrap());
    let key = |set: &[(&str, &str)]| {
        let service = open(set).ok().unwrap();
        service.map(|service| service.hidden().to_owned())
    };
    assert_eq!(key(&[at]), None);
    let allowed = (KEYS.keychain, "1");
    assert_eq!(key(&[at, allowed]).as_deref(), Some("from-keychain"));
    let file = home.path().join(KEYS.file);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "from-file\n").unwrap();
    let mode = |mode| std::fs::set_permissions(&file, PermissionsExt::from_mode(mode)).unwrap();
    mode(0o600);
    assert_eq!(key(&[at, allowed]).as_deref(), Some("from-file"));
    let (first, second) = ((KEYS.names[0], "first"), (KEYS.names[1], "second"));
    assert_eq!(key(&[at, second]).as_deref(), Some("second"));
    assert_eq!(key(&[at, second, first]).as_deref(), Some("first"));
    // The owner chose a model of this computer, or none.
    for model in ["off", "BAAI/bge-small-en-v1.5"] {
        assert_eq!(key(&[at, first, (EMBED, model)]), None);
    }
    for bits in [0o644, 0o640] {
        mode(bits);
        let why = open(&[at]).err().unwrap();
        assert!(
            why.contains("chmod 600") && !why.contains("from-file"),
            "{why}"
        );
    }
}

#[test]
fn settings_choose_the_size_and_a_bad_one_is_named_without_its_value() {
    let key = (KEYS.names[1], VALUE);
    let dims = |set: &[(&str, &str)]| open(set).ok().unwrap().unwrap().dims();
    assert_eq!(dims(&[key]), 2048);
    // A far match counts as none with a remote model too.
    assert_eq!(open(&[key]).ok().unwrap().unwrap().floor(), Some(0.2));
    assert_eq!(dims(&[key, (DIMENSIONS, "4096")]), 4096);
    for bad in [
        (DIMENSIONS, "1024"),
        (DIMENSIONS, "many"),
        (URL, "http://gateway.example"),
        (MODEL, "two words"),
        (KEYS.names[0], "two words"),
    ] {
        let why = open(&[key, bad]).err().unwrap();
        assert!(!why.contains(VALUE) && !why.contains(bad.1), "{why}");
    }
}
