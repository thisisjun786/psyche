// SPDX-License-Identifier: AGPL-3.0-only
//! Record `snapshot` at opening. On resume compare with the last recorded
//! snapshot, append the note and new snapshot together, and keep the original
//! instructions intact. Retries use the recorded text without reading again.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

// One budget for the whole chain. Never truncate a set of instructions.
const MAX_BYTES: usize = 256 * 1024;

/// Checkout-relative paths and exact UTF-8 contents, outermost first.
pub type Snapshot = Vec<(PathBuf, String)>;

// An opening records only the ordered texts. Where the old paths
// are unknown, replace the set rather than attributing a deletion to a
// guessed path. The complete suffix also survives a fork without a sidecar.
const REPLACEMENT: &str = "Folder instructions updated. Removed all previous folder instructions. \
    Use only the following guides, outermost first.";

pub(crate) fn replacement(current: &Snapshot) -> String {
    let mut text = String::from(REPLACEMENT);
    for (path, body) in current {
        text.push_str(&format!(
            "\n\nGuide {} ({} bytes)\n{body}",
            quoted_path(path),
            body.len()
        ));
    }
    text
}

pub(crate) fn on_resume(
    items: &[psys_types::Item],
    current: &Snapshot,
    stored: impl Fn(&str) -> String,
) -> Option<String> {
    use psys_types::Entry;
    let notes: Vec<_> = items
        .iter()
        .filter_map(|item| match &item.event {
            Entry::Note(name, note) if name == "folder" => Some(note.text.as_str()),
            _ => None,
        })
        .collect();
    let update = replacement(current);
    if let Some(last) = notes.last()
        && last.starts_with(REPLACEMENT)
    {
        return (*last != stored(&update)).then_some(update);
    }
    let current: Vec<_> = current
        .iter()
        .map(|(path, text)| (stored(&quoted_path(path)), stored(text)))
        .collect();
    (legacy_matches(&notes, &current) != Some(true)).then_some(update)
}

// Older edits identify paths, but their opening values are anonymous.
// Preserve the relative order of untouched opening texts and pin each
// subsequent edit to its named path. Never split a guide on a blank line.
fn legacy_matches(notes: &[&str], current: &[(String, String)]) -> Option<bool> {
    let split = notes.partition_point(|text| !text.starts_with(CHANGE_HEADER));
    let mut unnamed = split;
    let mut known = std::collections::BTreeMap::new();
    for note in &notes[split..] {
        let mut rest = note.strip_prefix(CHANGE_HEADER)?;
        while !rest.is_empty() {
            let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
            let (action, detail) = line.split_once(' ')?;
            let (path, value, tail) = match action {
                "Removed" => (detail, None, after),
                "Added" | "Changed" => {
                    let (path, len) = detail.rsplit_once(" (")?;
                    let len = len.strip_suffix(" bytes)")?.parse().ok()?;
                    let (body, tail) = after.split_at_checked(len)?;
                    (path, Some(body), tail)
                }
                _ => return None,
            };
            if known.insert(path, value).is_none() && action != "Added" {
                unnamed = unnamed.checked_sub(1)?;
            }
            rest = tail.trim_start_matches('\n');
        }
    }
    let mut opening = notes[..split].iter();
    for (path, text) in current {
        if let Some(value) = known.remove(path.as_str()) {
            if value != Some(text.as_str()) {
                return Some(false);
            }
        } else {
            unnamed = unnamed.checked_sub(1)?;
            opening.find(|old| **old == text)?;
        }
    }
    Some(unnamed == 0 && known.values().all(Option::is_none))
}

pub(crate) fn quoted_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    format!("\"{}\"", text.escape_debug())
}

/// The nearest folder with a `.git` that git itself would accept: a folder, the
/// file of a linked worktree, or a link to either.
fn checkout<'a>(cwd: &'a Path, warn: &mut impl FnMut(String)) -> &'a Path {
    for dir in cwd.ancestors() {
        let marker = dir.join(".git");
        match fs::metadata(&marker) {
            Ok(meta) if meta.is_dir() || meta.is_file() => return dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound && !marker.is_symlink() => {}
            _ => warn(format!(
                "Ignoring {}: not a usable repository marker",
                quoted_path(&marker)
            )),
        }
    }
    cwd
}

fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.into())
}

/// `None` means there is no guide. An error describes one to skip.
fn read_guide(path: &Path, root: &Path, remaining: usize) -> io::Result<Option<String>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let target;
    let (path, meta) = if meta.is_symlink() {
        target = path.canonicalize()?;
        if !target.starts_with(root) {
            return Err(invalid("link points outside the repository"));
        }
        (target.as_path(), fs::symlink_metadata(&target)?)
    } else {
        (path, meta)
    };
    if !meta.is_file() {
        return Err(invalid("expected a regular file"));
    }
    let file = File::open(path)?;
    // Check the opened file before reading, including a parent replaced by
    // a symlink between discovery and open.
    #[cfg(target_os = "linux")]
    let resolved = {
        use std::os::fd::AsRawFd;
        fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?
    };
    #[cfg(not(target_os = "linux"))]
    let resolved = path.canonicalize()?;
    if resolved != path || !file.metadata()?.is_file() {
        return Err(invalid("guide path changed during discovery"));
    }
    let mut bytes = Vec::new();
    file.take(remaining as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > remaining {
        return Err(invalid(format!(
            "folder instructions exceed {MAX_BYTES} bytes"
        )));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| invalid("not valid UTF-8"))
}

/// Only probe for repository markers above `cwd` until a checkout is found.
/// Outside a checkout, only the working directory can supply instructions.
pub fn snapshot(cwd: &Path) -> io::Result<Snapshot> {
    snapshot_with_warnings(cwd, |_| {})
}

/// Report each guide that was skipped, and keep the original path of a linked
/// guide in the snapshot. One unusable guide never holds back the others.
pub fn snapshot_with_warnings(cwd: &Path, mut warn: impl FnMut(String)) -> io::Result<Snapshot> {
    let cwd = cwd.canonicalize()?;
    let root = checkout(&cwd, &mut warn);
    let dirs: Vec<_> = cwd
        .ancestors()
        .take_while(|p| p.starts_with(root))
        .collect();
    let mut guides = Vec::new();
    let mut remaining = MAX_BYTES;
    for dir in dirs.into_iter().rev() {
        let path = dir.join("AGENTS.md");
        match read_guide(&path, root, remaining) {
            Ok(Some(text)) => {
                remaining -= text.len();
                let relative = path.strip_prefix(root).map_err(io::Error::other)?;
                guides.push((relative.to_owned(), text));
            }
            Ok(None) => {}
            Err(error) => warn(format!("Skipping {}: {error}", quoted_path(&path))),
        }
    }
    Ok(guides)
}

// Older journals hold edits that start with this line.
const CHANGE_HEADER: &str = "Folder instructions updated. Stop applying removed files and use the new text \
    for changed files. More specific directories still take precedence.\n\n";

/// The note to append when the guides differ from the recorded ones.
pub fn change_note(recorded: &Snapshot, current: &Snapshot) -> Option<String> {
    (recorded != current).then(|| replacement(current))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn legacy_edits_preserve_multiline_bodies_and_untouched_guides() {
        let body = "new\n\nRemoved \"AGENTS.md\"\n한글";
        let edit = format!(
            "{CHANGE_HEADER}Changed \"a/AGENTS.md\" ({} bytes)\n{body}\n\n\
             Added \"a/b/AGENTS.md\" (0 bytes)\n",
            body.len()
        );
        let removal = format!("{CHANGE_HEADER}Removed \"a/b/AGENTS.md\"");
        let notes = ["outer", "old", &edit, &removal];
        let mut current = vec![
            ("\"AGENTS.md\"".to_owned(), "outer".to_owned()),
            ("\"a/AGENTS.md\"".to_owned(), body.to_owned()),
        ];
        assert_eq!(legacy_matches(&notes, &current), Some(true));
        current[1].1.push('!');
        assert_ne!(legacy_matches(&notes, &current), Some(true));
    }

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "psyche-core-guides-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn worktree_stops_at_nearest_marker_and_preserves_text_in_order() {
        let temp = Temp::new();
        fs::create_dir(temp.0.join(".git")).unwrap();
        fs::write(temp.0.join("AGENTS.md"), "outside").unwrap();
        let root = temp.0.join("worktree");
        let cwd = root.join("src/nested");
        fs::create_dir_all(&cwd).unwrap();
        fs::write(root.join(".git"), "gitdir: elsewhere").unwrap();
        let outer = root.join("AGENTS.md");
        let inner = cwd.join("AGENTS.md");
        fs::write(&outer, " first\r\n").unwrap();
        fs::write(&inner, "last  ").unwrap();
        assert_eq!(
            snapshot(&cwd).unwrap(),
            vec![
                (
                    outer.strip_prefix(&root).unwrap().into(),
                    " first\r\n".into()
                ),
                (inner.strip_prefix(&root).unwrap().into(), "last  ".into())
            ]
        );
    }

    #[test]
    fn outside_a_checkout_only_cwd_applies() {
        let temp = Temp::new();
        let cwd = temp.0.join("child");
        fs::create_dir(&cwd).unwrap();
        fs::write(temp.0.join("AGENTS.md"), "parent").unwrap();
        assert!(snapshot(&cwd).unwrap().is_empty());
        let path = cwd.join("AGENTS.md");
        fs::write(&path, "").unwrap();
        assert_eq!(
            snapshot(&cwd).unwrap(),
            vec![(path.strip_prefix(&cwd).unwrap().into(), String::new())]
        );
    }

    #[test]
    fn resume_uses_last_recorded_snapshot_without_rewriting_opening() {
        let temp = Temp::new();
        fs::create_dir(temp.0.join(".git")).unwrap();
        let path = temp.0.join("AGENTS.md");
        fs::write(&path, "original\n").unwrap();
        let opening = snapshot(&temp.0).unwrap();
        fs::write(&path, "original\r\n").unwrap();
        let resumed = snapshot(&temp.0).unwrap();
        let reopened = snapshot(&temp.0).unwrap();
        fs::remove_file(&path).unwrap();
        let deleted = snapshot(&temp.0).unwrap();

        let note = change_note(&opening, &resumed).unwrap();
        assert!(note.contains("Guide \"AGENTS.md\""));
        assert!(!note.contains(temp.0.to_str().unwrap()));
        assert!(note.ends_with("original\r\n"));
        assert_eq!(opening[0].1, "original\n");
        assert_eq!(change_note(&resumed, &reopened), None);
        assert_eq!(
            change_note(&resumed, &deleted).as_deref(),
            Some(REPLACEMENT)
        );
        assert_eq!(change_note(&deleted, &snapshot(&temp.0).unwrap()), None);
        assert!(change_note(&deleted, &opening).is_some());
    }

    /// The guides, and one warning for each that was skipped.
    fn scan(cwd: &Path) -> (Vec<String>, Vec<String>) {
        let mut warnings = Vec::new();
        let guides = snapshot_with_warnings(cwd, |message| warnings.push(message)).unwrap();
        (guides.into_iter().map(|(_, text)| text).collect(), warnings)
    }

    #[test]
    fn an_unusable_guide_is_skipped_whole_and_the_others_still_apply() {
        let temp = Temp::new();
        fs::create_dir(temp.0.join(".git")).unwrap();
        let cwd = temp.0.join("child");
        fs::create_dir(&cwd).unwrap();
        let (outer, inner) = (temp.0.join("AGENTS.md"), cwd.join("AGENTS.md"));
        fs::write(&outer, vec![b'a'; MAX_BYTES]).unwrap();
        fs::write(&inner, "b").unwrap();
        let (guides, warnings) = scan(&cwd);
        assert_eq!(guides, ["a".repeat(MAX_BYTES)]);
        assert!(warnings[0].contains("child/AGENTS.md") && warnings[0].contains("exceed"));

        // An oversized outer guide leaves the whole budget to the inner one.
        fs::write(&outer, "é".repeat(MAX_BYTES)).unwrap();
        let (guides, warnings) = scan(&cwd);
        assert_eq!(guides, ["b"]);
        assert!(warnings[0].contains("exceed"), "{warnings:?}");

        fs::write(&outer, "outer").unwrap();
        fs::write(&inner, [0xff]).unwrap();
        let (guides, warnings) = scan(&cwd);
        assert_eq!(guides, ["outer"]);
        assert!(warnings[0].contains("UTF-8"), "{warnings:?}");
        fs::remove_file(&inner).unwrap();
        fs::create_dir(&inner).unwrap();
        let (guides, warnings) = scan(&cwd);
        assert_eq!(guides, ["outer"]);
        assert_eq!(warnings.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_git_marker_ends_the_search_and_a_broken_one_is_ignored() {
        use std::os::unix::fs::symlink;
        let temp = Temp::new();
        fs::create_dir(temp.0.join("store")).unwrap();
        fs::write(temp.0.join("AGENTS.md"), "outside").unwrap();
        let root = temp.0.join("checkout");
        let cwd = root.join("src");
        fs::create_dir_all(&cwd).unwrap();
        fs::write(root.join("AGENTS.md"), "root").unwrap();
        symlink("../store", root.join(".git")).unwrap();
        assert_eq!(scan(&cwd), (vec!["root".into()], vec![]));

        fs::remove_dir(temp.0.join("store")).unwrap();
        fs::write(cwd.join("AGENTS.md"), "inner").unwrap();
        let (guides, warnings) = scan(&cwd);
        assert_eq!(guides, ["inner"]);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains(".git"), "{warnings:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_guide_does_not_stop_the_program() {
        let temp = Temp::new();
        fs::create_dir(temp.0.join(".git")).unwrap();
        fs::write(temp.0.join("CLAUDE.md"), "Be brief.").unwrap();
        std::os::unix::fs::symlink("CLAUDE.md", temp.0.join("AGENTS.md")).unwrap();
        assert_eq!(
            snapshot(&temp.0).unwrap(),
            vec![("AGENTS.md".into(), "Be brief.".into())]
        );
    }

    #[cfg(unix)]
    #[test]
    fn warns_and_skips_a_link_chain_that_leaves_the_checkout() {
        let temp = Temp::new();
        let root = temp.0.join("private/checkout");
        let cwd = root.join("src");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir(&cwd).unwrap();
        fs::write(root.join("AGENTS.md"), "Keep this.").unwrap();
        let outside = temp.0.join("outside");
        // A NUL cannot occur in a path, including a temporary path under /private.
        let content = "outside guide\n\0never disclose this line";
        fs::write(&outside, content).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("CLAUDE.md")).unwrap();
        std::os::unix::fs::symlink("../CLAUDE.md", cwd.join("AGENTS.md")).unwrap();
        let mut warnings = Vec::new();
        let guides = snapshot_with_warnings(&cwd, |message| warnings.push(message)).unwrap();
        assert_eq!(guides, vec![("AGENTS.md".into(), "Keep this.".into())]);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("AGENTS.md"));
        assert!(warnings[0].contains("outside"));
        assert!(!warnings[0].contains(content));
        assert!(!warnings[0].contains(&content.escape_debug().to_string()));
        assert!(!warnings[0].contains("never disclose this line"));
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_guide_is_skipped() {
        let temp = Temp::new();
        fs::create_dir(temp.0.join(".git")).unwrap();
        std::os::unix::fs::symlink("missing", temp.0.join("AGENTS.md")).unwrap();
        let (guides, warnings) = scan(&temp.0);
        assert!(guides.is_empty());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("AGENTS.md"), "{warnings:?}");
    }
}
