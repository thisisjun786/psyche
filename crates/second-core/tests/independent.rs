// SPDX-License-Identifier: AGPL-3.0-only
//! What makes this core proof of anything: it is small, and it borrows neither
//! the first core nor the engines that core was built with.
use std::path::Path;

fn sources(folder: &Path, found: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else {
            let text = std::fs::read_to_string(&path).unwrap();
            found.push((path.display().to_string(), text));
        }
    }
}

#[test]
fn the_whole_core_is_small_and_names_no_other_product() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = Vec::new();
    sources(&root.join("src"), &mut found);
    let lines: usize = found.iter().map(|(_, text)| text.lines().count()).sum();
    assert!((1..=1_000).contains(&lines), "{lines} lines");

    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    found.push(("Cargo.toml".into(), manifest));
    for (path, text) in found {
        let text = text.to_lowercase().replace('_', "-");
        for name in [
            "psyche-core",
            "psys::",
            "psyche-system",
            "psys-cognition",
            "psys-world",
            "psys-behavior",
            "psys-model",
            "moirai",
            "cradle",
            "pieria",
        ] {
            assert!(!text.contains(name), "{path} names {name}");
        }
    }
}
