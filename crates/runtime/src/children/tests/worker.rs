// SPDX-License-Identifier: AGPL-3.0-only
use std::fs;

#[test]
fn artifact_evidence_must_be_a_private_regular_file_with_exact_bytes() {
    use psyche_outlets::worker::Artifact;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("report");
    let source = dir.path().join("original");
    let verify = || {
        crate::children::worker::verify(
            dir.path(),
            &["report".into()],
            vec![Artifact {
                path: "report".into(),
                text: "review".into(),
            }],
        )
    };
    fs::write(&source, "review").unwrap();
    std::os::unix::fs::symlink(&source, &file).unwrap();
    assert!(verify().is_none());
    fs::remove_file(&file).unwrap();
    fs::hard_link(&source, &file).unwrap();
    assert!(verify().is_none());
    fs::remove_file(&source).unwrap();
    assert!(verify().is_some());
    fs::write(file, "broken").unwrap();
    assert!(verify().is_none());
}
