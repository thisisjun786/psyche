// SPDX-License-Identifier: AGPL-3.0-only
#[path = "../behavior/layers.rs"]
mod layers;

#[test]
fn opening_only_pins_declared_and_available_kits() {
    let coding = layers::arms(&["coding".into()], &["read", "edit", "shell"]);
    let desk = layers::arms(&[], &["read", "edit", "shell"]);
    let denied = layers::arms(&["coding".into()], &["read"]);
    assert!(!coding["A"].contains("check its outcome before retrying"));
    assert!(coding["B"].contains("check its outcome before retrying"));
    assert!(coding["C"].contains("Working with code"));
    assert_eq!(desk["B"], desk["C"]);
    assert_eq!(denied["B"], denied["C"]);
    assert!(desk["D"].contains("Working with code"));
    assert_ne!(coding["C"], coding["D"]);
}

#[test]
fn behavioral_gate() {
    assert!(
        std::process::Command::new("python3")
            .args(["-m", "unittest", "discover", "-s", "behavior"])
            .status()
            .unwrap()
            .success()
    );
}
