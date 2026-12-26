// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Record `snapshot` at opening. On resume compare with the last recorded
//! snapshot, append the note and new snapshot together, and keep the original
//! instructions intact. Retries use the recorded text without reading again.

use std::fs::{self, File, Metadata};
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
    items: &[psyche_types::Item],
    current: &Snapshot,
    stored: impl Fn(&str) -> String,
) -> Option<String> {
    use psyche_types::Entry;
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

fn metadata(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn checkout(cwd: &Path) -> io::Result<&Path> {
    for dir in cwd.ancestors() {
        // A linked worktree has a file here. Never follow the marker.
        if let Some(meta) = metadata(&dir.join(".git"))? {
            if meta.is_dir() || meta.is_file() {
                return Ok(dir);
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid .git marker in {}", quoted_path(dir)),
            ));
        }
    }
    Ok(cwd)
}

fn read_guide(
    path: &Path,
    root: &Path,
    remaining: usize,
    warn: &mut impl FnMut(String),
) -> io::Result<Option<String>> {
    let Some(meta) = metadata(path)? else {
        return Ok(None);
    };
    let target;
    let (path, meta) = if meta.is_symlink() {
        target = path.canonicalize()?;
        if !target.starts_with(root) {
            warn(format!(
                "Skipping {}: link points outside the repository",
                quoted_path(path)
            ));
            return Ok(None);
        }
        (target.as_path(), fs::symlink_metadata(&target)?)
    } else {
        (path, meta)
    };
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a regular file",
        ));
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
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "guide path changed during discovery",
        ));
    }
    let mut text = String::new();
    file.take(remaining as u64 + 1).read_to_string(&mut text)?;
    if text.len() > remaining {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("folder instructions exceed {MAX_BYTES} bytes"),
        ));
    }
    Ok(Some(text))
}

/// Only probe for repository markers above `cwd` until a checkout is found.
/// Outside a checkout, only the working directory can supply instructions.
pub fn snapshot(cwd: &Path) -> io::Result<Snapshot> {
    snapshot_with_warnings(cwd, |_| {})
}

/// Report skipped links while keeping the guide's original path in the snapshot.
pub fn snapshot_with_warnings(cwd: &Path, mut warn: impl FnMut(String)) -> io::Result<Snapshot> {
    let cwd = cwd.canonicalize()?;
    let root = checkout(&cwd)?;
    let dirs: Vec<_> = cwd
        .ancestors()
        .take_while(|p| p.starts_with(root))
        .collect();
    let mut guides = Vec::new();
    let mut remaining = MAX_BYTES;
    for dir in dirs.into_iter().rev() {
        let path = dir.join("AGENTS.md");
        if let Some(text) = read_guide(&path, root, remaining, &mut warn).map_err(|error| {
            io::Error::new(error.kind(), format!("{}: {error}", quoted_path(&path)))
        })? {
            remaining -= text.len();
            let relative = path.strip_prefix(root).map_err(io::Error::other)?;
            guides.push((relative.to_owned(), text));
        }
    }
    Ok(guides)
}

const CHANGE_HEADER: &str = "Folder instructions updated. Stop applying removed files and use the new text \
    for changed files. More specific directories still take precedence.\n\n";

/// A conversation suffix only. Missing files no longer apply, even when
/// there are no instructions left. Empty files are distinct from removals.
pub fn change_note(recorded: &Snapshot, current: &Snapshot) -> Option<String> {
    let mut changes = Vec::new();
    for (path, _) in recorded {
        if !current.iter().any(|(p, _)| p == path) {
            changes.push(format!("Removed {}", quoted_path(path)));
        }
    }
    for (path, text) in current {
        let action = match recorded.iter().find(|(p, _)| p == path) {
            Some((_, previous)) if previous == text => continue,
            Some(_) => "Changed",
            None => "Added",
        };
        changes.push(format!(
            "{action} {} ({} bytes)\n{text}",
            quoted_path(path),
            text.len()
        ));
    }
    (!changes.is_empty()).then(|| format!("{CHANGE_HEADER}{}", changes.join("\n\n")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn legacy_edits_preserve_multiline_bodies_and_untouched_guides() {
        let original = vec![
            ("AGENTS.md".into(), "outer".into()),
            ("a/AGENTS.md".into(), "old".into()),
        ];
        let mut next = original.clone();
        next[1].1 = "new\n\nRemoved \"AGENTS.md\"\n한글".into();
        next.push(("a/b/AGENTS.md".into(), String::new()));
        let edit = change_note(&original, &next).unwrap();
        let mut last = next.clone();
        last.pop();
        let removal = change_note(&next, &last).unwrap();
        let notes = ["outer", "old", &edit, &removal];
        let mut current: Vec<_> = last
            .iter()
            .map(|(path, text)| (quoted_path(path), text.clone()))
            .collect();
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
        assert!(note.contains("Changed \"AGENTS.md\""));
        assert!(!note.contains(temp.0.to_str().unwrap()));
        assert!(note.ends_with("original\r\n"));
        assert_eq!(opening[0].1, "original\n");
        assert_eq!(change_note(&resumed, &reopened), None);
        let removal = change_note(&resumed, &deleted).unwrap();
        assert!(removal.ends_with("Removed \"AGENTS.md\""));
        assert_eq!(change_note(&deleted, &snapshot(&temp.0).unwrap()), None);
        assert!(change_note(&deleted, &opening).unwrap().contains("Added "));
    }

    #[test]
    fn rejects_partial_or_invalid_snapshots() {
        let temp = Temp::new();
        fs::create_dir(temp.0.join(".git")).unwrap();
        let cwd = temp.0.join("child");
        fs::create_dir(&cwd).unwrap();
        fs::write(temp.0.join("AGENTS.md"), vec![b'a'; MAX_BYTES]).unwrap();
        assert_eq!(snapshot(&cwd).unwrap()[0].1.len(), MAX_BYTES);
        let path = cwd.join("AGENTS.md");
        fs::write(&path, "b").unwrap();
        assert_eq!(
            snapshot(&cwd).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        fs::remove_file(temp.0.join("AGENTS.md")).unwrap();
        fs::write(&path, [0xff]).unwrap();
        assert_eq!(
            snapshot(&cwd).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(snapshot(&cwd).is_err());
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
    fn a_dangling_guide_is_still_an_error() {
        let temp = Temp::new();
        fs::create_dir(temp.0.join(".git")).unwrap();
        std::os::unix::fs::symlink("missing", temp.0.join("AGENTS.md")).unwrap();
        assert_eq!(
            snapshot(&temp.0).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
}
