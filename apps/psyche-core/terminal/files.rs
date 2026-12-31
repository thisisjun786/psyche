// SPDX-License-Identifier: AGPL-3.0-only

use crate::answer::diff_ink;
use crate::style::{Ink, Line, keys};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

const STATUS_LIMIT: u64 = 256 * 1024;

#[derive(Default)]
pub(crate) struct Files {
    root: Option<File>,
    branch: String,
    changes: Vec<Change>,
    selected: usize,
    code: Vec<Line>,
    offset: usize,
}

struct Change {
    status: String,
    path: Vec<u8>,
    label: String,
    /// Changes since the last commit, when Git can compare the file as text.
    diff: Option<Diff>,
}

impl Change {
    /// The name after `line`, with the counts at the end while there is room.
    fn row(&self, mut line: Line, ink: Ink, columns: usize) -> Line {
        line.push(ink, &self.label);
        let diff = self.diff.as_ref();
        let counts = diff.map_or_else(Line::default, |d| Diff::counts(d.added, d.removed));
        // The counts go first when there is no room for a useful name.
        if columns >= counts.width() + 20 {
            line = line.shorten(columns - counts.width());
            line.append(&counts);
        }
        line.shorten(columns)
    }
}

#[derive(Default)]
struct Diff {
    added: usize,
    removed: usize,
    hunks: String,
}

impl Diff {
    /// Added and removed lines, as in `  +3 -1`. Nothing for a side without any.
    fn counts(added: usize, removed: usize) -> Line {
        let mut line = Line::default();
        for (ink, sign, count) in [(Ink::Added, '+', added), (Ink::Failed, '-', removed)] {
            if count > 0 {
                line.push(Ink::Text, if line.is_empty() { "  " } else { " " });
                line.push(ink, &format!("{sign}{count}"));
            }
        }
        line
    }

    /// Each hunk with the number a line has in the new file, or had in the old one.
    fn rows(&self) -> Vec<Line> {
        let (mut old, mut new) = (0, 0);
        let mut rows = Vec::new();
        for line in self.hunks.lines() {
            if let Some((from, to)) = hunk(line) {
                (old, new) = (from, to);
                if !rows.is_empty() {
                    rows.push(Line::new(Ink::Muted, "   ..."));
                }
                continue;
            }
            let ink = diff_ink(line);
            let number = match ink {
                Ink::Failed => old,
                _ => new,
            };
            // "\\ No newline at end of file" describes the line above it.
            if line.starts_with('\\') {
                rows.push(Line::new(Ink::Muted, format!("      {line}")));
                continue;
            }
            old += usize::from(ink != Ink::Added);
            new += usize::from(ink != Ink::Failed);
            let line = line.replace('\t', "    ");
            rows.push(Line::new(Ink::Muted, format!("{number:>4}  ")).with(ink, line));
        }
        rows
    }
}

/// Where a hunk starts in the old and the new file, from `@@ -3,2 +3,4 @@`.
fn hunk(line: &str) -> Option<(usize, usize)> {
    let mut parts = line.strip_prefix("@@ -")?.split(" +");
    let mut start = || parts.next()?.split([',', ' ']).next()?.parse().ok();
    Some((start()?, start()?))
}

impl Files {
    pub fn scan(cwd: &Path) -> Self {
        scan(cwd).unwrap_or_default()
    }

    /// Take a new scan without losing the chosen file or the place in its code.
    pub fn refresh(&mut self, next: Self) {
        let old = std::mem::replace(self, next);
        let Some(chosen) = old.changes.get(old.selected) else {
            return;
        };
        if let Some(at) = self.changes.iter().position(|c| c.path == chosen.path) {
            self.selected = at;
            if !old.code.is_empty() {
                self.open();
                self.scroll(old.offset as isize);
            }
        }
    }

    /// Whether Git could list the changes here.
    pub fn available(&self) -> bool {
        self.root.is_some()
    }

    /// The branch, only where Git could list the changes.
    pub fn branch(&self) -> Option<&str> {
        self.root.as_ref().map(|_| self.branch.as_str())
    }

    /// The changed files as a section of the board.
    pub fn section(&self, columns: usize) -> Vec<Line> {
        const SHOWN: usize = 12;
        let muted = |text: String| Line::new(Ink::Muted, text).clip(columns);
        let mut title = Line::new(Ink::Mark, "Changes");
        if self.changes.is_empty() {
            return vec![title, muted("No changed files".into())];
        }
        let unit = if self.changes.len() == 1 {
            "file"
        } else {
            "files"
        };
        title.push(Ink::Muted, &format!("  {} {unit}", self.changes.len()));
        let diffs = || self.changes.iter().filter_map(|c| c.diff.as_ref());
        title.append(&Diff::counts(
            diffs().map(|d| d.added).sum(),
            diffs().map(|d| d.removed).sum(),
        ));
        let mut rows = vec![title.clip(columns)];
        rows.extend(self.changes.iter().take(SHOWN).map(|change| {
            let line = Line::new(Ink::Muted, format!("{} ", change.status));
            change.row(line, Ink::Text, columns)
        }));
        if let Some(more @ 1..) = self.changes.len().checked_sub(SHOWN) {
            rows.push(muted(format!("   {more} more")));
        }
        rows.push(keys(&[("tab", "review")], columns));
        rows
    }

    pub fn select(&mut self, delta: isize) {
        let next = self
            .selected
            .saturating_add_signed(delta)
            .min(self.changes.len().saturating_sub(1));
        if next != self.selected {
            self.selected = next;
            self.code.clear();
            self.offset = 0;
        }
    }

    pub fn open(&mut self) {
        let (Some(root), Some(change)) = (&self.root, self.changes.get(self.selected)) else {
            return;
        };
        self.offset = 0;
        if let Some(diff) = change.diff.as_ref().filter(|diff| !diff.hunks.is_empty()) {
            self.code = diff.rows();
            return;
        }
        self.code = match preview(root, &change.path) {
            Some(text) if text.is_empty() => vec![Line::new(Ink::Muted, "(empty file)")],
            Some(text) => text
                .lines()
                .map(|line| Line::new(Ink::Text, line.replace('\t', "    ")))
                .collect(),
            None => vec![Line::new(Ink::Muted, "Preview unavailable")],
        };
    }

    pub fn scroll(&mut self, delta: isize) {
        self.offset = self
            .offset
            .saturating_add_signed(delta)
            .min(self.code.len().saturating_sub(1));
    }

    fn list_size(&self, height: usize) -> usize {
        let header = usize::from(height >= 4);
        ((height - header) / 2).max(1).min(self.changes.len())
    }

    pub fn page_size(&self, height: usize) -> isize {
        // A full page reserves a header, selected file name and scroll hint.
        height.saturating_sub(self.list_size(height) + 3).max(1) as isize
    }

    pub fn rows(&self, columns: usize, height: usize) -> Vec<Line> {
        if columns == 0 || height == 0 {
            return vec![];
        }
        let muted = |text: &str| Line::new(Ink::Muted, text).clip(columns);
        let Some(selected) = self.changes.get(self.selected) else {
            return vec![muted("No changed files")];
        };
        let mut rows = Vec::new();
        if height >= 4 {
            let mut header = Line::new(Ink::Muted, "Changed files  ");
            header.append(&keys(&[("up/down", "select")], columns));
            rows.push(header.clip(columns));
        }
        let count = self.list_size(height);
        let start = (self.selected + 1).saturating_sub(count);
        for (i, change) in self.changes[start..start + count].iter().enumerate() {
            let chosen = start + i == self.selected;
            let mut line = Line::new(Ink::Accent, if chosen { "\u{276f} " } else { "  " });
            if columns >= 10 {
                line.push(Ink::Muted, &format!("{} ", change.status));
            }
            let ink = if chosen { Ink::Text } else { Ink::Muted };
            rows.push(change.row(line, ink, columns));
        }
        if rows.len() == height {
            return rows;
        }
        if height - rows.len() >= 2 {
            let name = selected.label.rsplit('/').next().unwrap_or_default();
            let line = Line::new(Ink::Muted, "-- ").with(Ink::Text, name);
            rows.push(line.with(Ink::Muted, " --").clip(columns));
        }
        if self.code.is_empty() {
            rows.push(keys(&[("enter", "preview")], usize::MAX).clip(columns));
            return rows;
        }
        let room = height - rows.len();
        let hint = room > 1 && self.code.len() > room;
        let code = self.code[self.offset..].iter();
        let shown = code.take(room - usize::from(hint));
        rows.extend(shown.map(|line| line.clip(columns)));
        if hint {
            rows.push(keys(&[("pgup/pgdn", "scroll")], usize::MAX).clip(columns));
        }
        rows
    }
}

fn scan(cwd: &Path) -> Option<Files> {
    let cwd = cwd.canonicalize().ok()?;
    let root = cwd.ancestors().find(|dir| dir.join(".git").exists())?;
    let directory = File::open(root).ok()?;
    // Even status can run clean/process filters when comparing tracked files.
    let keys = git(root, &["config", "--null", "--name-only", "--list"])?;
    if keys.split(|b| *b == 0).any(|key| {
        key.starts_with(b"filter.") && (key.ends_with(b".clean") || key.ends_with(b".process"))
    }) {
        return None;
    }
    let output = git(
        root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--branch",
            "--untracked-files=all",
            "--ignore-submodules=all",
        ],
    )?;
    let mut records = output.strip_suffix(b"\0")?.split(|b| *b == 0);
    let header = String::from_utf8_lossy(records.next()?.strip_prefix(b"## ")?);
    let branch = header
        .strip_prefix("No commits yet on ")
        .or_else(|| header.strip_prefix("Initial commit on "))
        .unwrap_or(&header)
        .split("...")
        .next()?;
    let mut changes = Vec::new();
    while let Some(record) = records.next() {
        let [x, y, b' ', path @ ..] = record else {
            return None;
        };
        // In -z mode a rename/copy lists the destination first, then the old name.
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            records.next()?;
        }
        changes.push(Change {
            status: String::from_utf8_lossy(&record[..2]).into_owned(),
            path: path.to_vec(),
            label: String::from_utf8_lossy(path).into_owned(),
            diff: None,
        });
    }
    for (path, diff) in diffs(root).unwrap_or_default() {
        if let Some(change) = changes.iter_mut().find(|change| change.path == path) {
            change.diff = Some(diff);
        }
    }
    Some(Files {
        root: Some(directory),
        branch: branch.into(),
        changes,
        ..Files::default()
    })
}

/// Every tracked file's changes since the last commit. `None` before the first
/// commit or past the read limit, which leaves only the file list.
fn diffs(root: &Path) -> Option<Vec<(Vec<u8>, Diff)>> {
    let output = git(
        root,
        &[
            "-c",
            "diff.autoRefreshIndex=false",
            "-c",
            "diff.suppressBlankEmpty=false",
            "diff",
            "--numstat",
            "--patch",
            "-z",
            "--unified=3",
            "--inter-hunk-context=0",
            "--find-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-relative",
            "--ignore-submodules=all",
            "HEAD",
            "--",
        ],
    )?;
    // Counts come first, each file ending in NUL. An extra NUL starts the patches.
    let mut rest = &output[..];
    let mut files = Vec::new();
    while !matches!(rest.first(), None | Some(0)) {
        let mut counts = [0; 2];
        for count in &mut counts {
            // A binary file has a dash here and no hunks below.
            let digits = std::str::from_utf8(field(&mut rest, b'\t')?).ok()?;
            *count = digits.parse().unwrap_or(0);
        }
        let mut path = field(&mut rest, 0)?;
        if path.is_empty() {
            // A rename lists the old name, then the new one.
            field(&mut rest, 0)?;
            path = field(&mut rest, 0)?;
        }
        let [added, removed] = counts;
        let diff = Diff {
            added,
            removed,
            hunks: String::new(),
        };
        files.push((path.to_vec(), diff));
    }
    let mut patches = Vec::new();
    let mut in_hunk = false;
    for line in rest.get(1..)?.split_inclusive(|b| *b == b'\n') {
        // Text from a file always has a sign or a space before it.
        if line.starts_with(b"diff --git ") {
            patches.push(String::new());
            in_hunk = false;
        }
        in_hunk |= line.starts_with(b"@@ ");
        if in_hunk {
            patches.last_mut()?.push_str(&String::from_utf8_lossy(line));
        }
    }
    if patches.len() == files.len() {
        for ((_, diff), hunks) in files.iter_mut().zip(patches) {
            diff.hunks = hunks;
        }
    }
    Some(files)
}

/// The bytes before the next `end`, which is skipped.
fn field<'a>(rest: &mut &'a [u8], end: u8) -> Option<&'a [u8]> {
    let at = rest.iter().position(|b| *b == end)?;
    let (found, after) = (&rest[..at], &rest[at + 1..]);
    *rest = after;
    Some(found)
}

fn git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut child = Command::new("git")
        .current_dir(root)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args([
            "--no-pager",
            "--no-optional-locks",
            "--git-dir=.git",
            "--work-tree=.",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut output = Vec::new();
    let read = child
        .stdout
        .take()?
        .take(STATUS_LIMIT + 1)
        .read_to_end(&mut output);
    if read.is_err() || output.len() as u64 > STATUS_LIMIT {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    child.wait().ok()?.success().then_some(output)
}

#[cfg(unix)]
fn preview(root: &File, path: &[u8]) -> Option<String> {
    use rustix::fs::{AtFlags, FileType, Mode, OFlags, openat, statat};

    const PREVIEW_LIMIT: u64 = 64 * 1024;
    // Keep each parent pinned, including the worktree captured at scan time.
    let mut file = root.try_clone().ok()?;
    let mut parts = path.split(|b| *b == b'/').peekable();
    while let Some(part) = parts.next() {
        if matches!(part, b"" | b"." | b"..") || part.eq_ignore_ascii_case(b".git") {
            return None;
        }
        let mut flags =
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOCTTY;
        if parts.peek().is_some() {
            flags |= OFlags::DIRECTORY;
        } else {
            let stat = statat(&file, part, AtFlags::SYMLINK_NOFOLLOW).ok()?;
            if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
                return None;
            }
        }
        file = openat(&file, part, flags, Mode::empty()).ok()?.into();
    }
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > PREVIEW_LIMIT {
        return None;
    }
    let mut text = String::new();
    let size = file
        .take(PREVIEW_LIMIT + 1)
        .read_to_string(&mut text)
        .ok()?;
    (size as u64 <= PREVIEW_LIMIT && !text.contains('\0')).then_some(text)
}

#[cfg(not(unix))]
fn preview(_: &File, _: &[u8]) -> Option<String> {
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::Files;
    use crate::style::{Ink, plain};
    use std::{fs, os::unix::fs::symlink, path::Path, process::Command};
    use tempfile::{TempDir, tempdir};

    fn git(root: &Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .env_clear()
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .current_dir(root)
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }

    /// The branch and the first row of the board's section.
    fn summary(files: &Files) -> String {
        let section = files.section(60);
        format!("{}  {}", files.branch().unwrap(), section[0].text())
    }

    fn repo() -> TempDir {
        let dir = tempdir().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        dir
    }

    fn panel(files: &Files) -> String {
        plain(&files.rows(60, 12)).join("\n")
    }

    #[test]
    fn scans_from_a_subdirectory_and_previews_only_on_enter() {
        let dir = repo();
        let root = dir.path();
        let sub = root.join("src");
        fs::create_dir(&sub).unwrap();
        assert_eq!(summary(&Files::scan(root)), "main  Changes");
        fs::write(root.join("a.txt"), "first body").unwrap();
        fs::write(sub.join("b file"), "one\ntwo\nthree").unwrap();
        let mut files = Files::scan(&sub);
        assert_eq!(summary(&files), "main  Changes  2 files");
        let rows = panel(&files);
        assert!(rows.contains("enter") && rows.contains("\u{276f} ?? a.txt"));
        assert!(!rows.contains("first body"));
        files.open();
        fs::remove_file(root.join("a.txt")).unwrap();
        assert!(panel(&files).contains("first body"));
        files.select(1);
        let rows = panel(&files);
        assert!(rows.contains("\u{276f} ?? src/b file") && !rows.contains("first body"));
        assert!(!rows.contains("three"));
        files.open();
        let narrow = plain(&files.rows(18, 6)).join("\n");
        assert!(narrow.contains("-- b file") && narrow.contains("pgup"));
        files.scroll(1);
        let rows = panel(&files);
        assert!(rows.contains("two") && !rows.contains("one"));
        files.scroll(isize::MAX);
        assert!(panel(&files).contains("three"));
        files.scroll(isize::MIN);
        assert!(panel(&files).contains("one"));
    }

    #[test]
    fn renamed_file_uses_the_destination_and_stays_within_the_panel() {
        let dir = repo();
        let root = dir.path();
        fs::write(root.join("old"), "code\tline\x1b[31m\n").unwrap();
        git(root, &["add", "old"]);
        git(root, &["commit", "-qm", "Initial"]);
        git(root, &["mv", "old", "new\n\x1b[2J-\u{754c}.txt"]);
        let mut files = Files::scan(root);
        assert_eq!(summary(&files), "main  Changes  1 file");
        files.open();
        let rows = panel(&files);
        assert!(rows.contains("new") && rows.contains("code"));
        assert!(!rows.contains("old"));
        for (w, h) in [(0, 3), (3, 0), (1, 1), (8, 3), (13, 5), (40, 12)] {
            let rows = files.rows(w, h);
            assert!(rows.len() <= h);
            assert!(
                rows.iter()
                    .all(|r| r.width() <= w && !r.text().contains(char::is_control))
            );
        }
    }

    #[test]
    fn refuses_symlinks_even_if_a_parent_is_replaced_after_scan() {
        let dir = repo();
        let root = dir.path();
        let outside = tempdir().unwrap();
        fs::write(outside.path().join("file"), "outside body").unwrap();
        symlink(outside.path().join("file"), root.join("a")).unwrap();
        fs::create_dir(root.join("b")).unwrap();
        fs::write(root.join("b/file"), "inside body").unwrap();
        let mut files = Files::scan(root);
        assert_eq!(summary(&files), "main  Changes  2 files");
        files.open();
        assert!(panel(&files).contains("unavailable"));
        files.select(1);
        files.open();
        assert!(panel(&files).contains("inside body"));
        fs::rename(root.join("b"), root.join("old")).unwrap();
        symlink(outside.path(), root.join("b")).unwrap();
        files.open();
        let rows = panel(&files);
        assert!(rows.contains("unavailable") && !rows.contains("body"));
    }

    #[test]
    fn skips_binary_oversized_and_missing_files() {
        let dir = repo();
        let root = dir.path();
        fs::write(root.join("a"), b"hidden\0bytes").unwrap();
        fs::write(root.join("b"), vec![b'x'; 1_000_000]).unwrap();
        fs::write(root.join("c"), "gone").unwrap();
        let mut files = Files::scan(root);
        fs::remove_file(root.join("c")).unwrap();
        for _ in 0..3 {
            files.open();
            let rows = panel(&files);
            assert!(rows.contains("unavailable") && !rows.contains("hidden"));
            files.select(1);
        }
    }

    #[test]
    fn status_does_not_run_repository_commands_or_refresh_the_index() {
        let dir = repo();
        let root = dir.path();
        fs::write(
            root.join(".gitattributes"),
            "file filter=local diff=local\n",
        )
        .unwrap();
        fs::write(root.join("file"), "initial").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "Initial"]);
        // Same size and an older mtime make Git compare the contents.
        let path = root.join("file");
        fs::write(&path, "changed").unwrap();
        fs::File::open(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        git(root, &["config", "core.fsmonitor", "echo monitor > ran"]);
        git(root, &["config", "diff.external", "echo external > ran"]);
        git(
            root,
            &["config", "diff.local.textconv", "echo textconv > ran"],
        );
        let index = fs::read(root.join(".git/index")).unwrap();
        assert_eq!(summary(&Files::scan(root)), "main  Changes  1 file  +1 -1");
        git(root, &["config", "filter.local.clean", "echo filter > ran"]);
        Files::scan(root);
        assert!(!root.join("ran").exists());
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    }

    #[test]
    fn a_new_scan_keeps_the_open_file_and_place() {
        let dir = repo();
        let root = dir.path();
        fs::write(root.join("b"), "one\ntwo\nthree").unwrap();
        let mut files = Files::scan(root);
        files.open();
        files.scroll(1);
        fs::write(root.join("a"), "new").unwrap();
        fs::write(root.join("b"), "one\nTWO\nthree").unwrap();
        files.refresh(Files::scan(root));
        let rows = panel(&files);
        assert!(rows.contains("\u{276f} ?? b") && rows.contains("TWO"));
        assert!(!rows.contains("one"));
        fs::remove_file(root.join("b")).unwrap();
        files.refresh(Files::scan(root));
        let rows = panel(&files);
        assert!(rows.contains("\u{276f} ?? a") && rows.contains("enter preview"));
    }

    #[test]
    fn a_tracked_file_shows_its_counts_and_numbered_changes() {
        let dir = repo();
        let root = dir.path();
        let body: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        for name in ["a", "old", "same"] {
            fs::write(root.join(name), &body).unwrap();
        }
        fs::write(root.join("bin"), b"\0one").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "Initial"]);
        git(root, &["config", "color.diff", "always"]);
        // Text that looks like a patch header belongs to the file.
        let changed = body
            .replace("line 2\n", "diff --git a/x b/x\n@@ -9 +9 @@\n")
            .replace("line 30\n", "\u{d55c}\u{ae00}");
        fs::write(root.join("a"), changed).unwrap();
        fs::write(root.join("bin"), b"\0two").unwrap();
        git(root, &["mv", "old", "new\nname"]);
        fs::write(root.join("new\nname"), body.clone() + "more\n").unwrap();
        fs::write(root.join("untracked"), "x\n").unwrap();

        let mut files = Files::scan(root);
        assert_eq!(summary(&files), "main  Changes  4 files  +4 -2");
        let rows = files.rows(60, 40);
        let names = [
            "\u{276f}  M a  +3 -2",
            "   M bin",
            "  RM new\\nname  +1",
            "  ?? untracked",
        ];
        assert_eq!(plain(&rows)[1..5], names);
        files.open();
        let rows = files.rows(60, 40);
        assert_eq!(
            plain(&rows)[6..],
            [
                "   1   line 1",
                "   2  -line 2",
                "   2  +diff --git a/x b/x",
                "   3  +@@ -9 +9 @@",
                "   4   line 3",
                "   5   line 4",
                "   6   line 5",
                "   ...",
                "  28   line 27",
                "  29   line 28",
                "  30   line 29",
                "  30  -line 30",
                "  31  +\u{d55c}\u{ae00}",
                "      \\ No newline at end of file",
            ]
        );
        assert_eq!(rows[7], diff_row("   2", Ink::Failed, "-line 2"));
        assert_eq!(rows[9], diff_row("   3", Ink::Added, "+@@ -9 +9 @@"));
    }

    fn diff_row(number: &str, ink: Ink, text: &str) -> crate::style::Line {
        crate::style::Line::new(Ink::Muted, format!("{number}  ")).with(ink, text)
    }
}
