// SPDX-License-Identifier: AGPL-3.0-only
use std::{fs, path::Path};

#[test]
fn external_workers_have_no_python_launcher() {
    fn check(path: &Path) {
        if path.is_symlink() || path.ends_with("target") {
            return;
        }
        if path.is_dir() {
            for file in fs::read_dir(path).unwrap() {
                check(&file.unwrap().path());
            }
        } else if path
            .extension()
            .is_some_and(|ext| ext == "rs" || ext == "py")
        {
            let source = fs::read_to_string(path).unwrap();
            for forbidden in [
                concat!("/usr/bin/", "python3"),
                concat!("supervisor", ".py"),
            ] {
                assert!(!source.contains(forbidden), "{}", path.display());
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for dir in ["crates", "apps/psyche-core"] {
        let path = root.join(dir);
        if path.is_dir() {
            check(&path);
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[path = "external/supervisor.rs"]
mod supervisor;
