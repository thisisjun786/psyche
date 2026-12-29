// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

use crate::editor::clip;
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
    code: Vec<String>,
    offset: usize,
}

struct Change {
    status: String,
    path: Vec<u8>,
    label: String,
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

    pub fn summary(&self) -> String {
        if self.root.is_none() {
            return "Git unavailable".into();
        }
        format!("{}  {} changed", self.branch, self.changes.len())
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
        self.code = match preview(root, &change.path) {
            Some(text) if text.is_empty() => vec!["(empty file)".into()],
            Some(text) => text
                .lines()
                .map(|line| line.replace('\t', "    "))
                .collect(),
            None => vec!["Preview unavailable".into()],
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

    pub fn rows(&self, columns: usize, height: usize) -> Vec<String> {
        if columns == 0 || height == 0 {
            return vec![];
        }
        let Some(selected) = self.changes.get(self.selected) else {
            let message = if self.root.is_some() {
                "No changed files"
            } else {
                "Git unavailable"
            };
            return vec![clip(message, columns)];
        };
        let mut rows = Vec::new();
        if height >= 4 {
            rows.push(clip("Changed files  Up/Down", columns));
        }
        let count = self.list_size(height);
        let start = (self.selected + 1).saturating_sub(count);
        for (i, change) in self.changes[start..start + count].iter().enumerate() {
            let mark = if start + i == self.selected { '>' } else { ' ' };
            let line = if columns < 10 {
                format!("{mark} {}", change.label)
            } else {
                format!("{mark} {} {}", change.status, change.label)
            };
            rows.push(clip(&line, columns));
        }
        if rows.len() == height {
            return rows;
        }
        if height - rows.len() >= 2 {
            let name = selected.label.rsplit('/').next().unwrap_or_default();
            rows.push(clip(&format!("-- {name} --"), columns));
        }
        if self.code.is_empty() {
            rows.push(clip("Enter to preview", columns));
            return rows;
        }
        let room = height - rows.len();
        let hint = room > 1 && self.code.len() > room;
        for line in self.code[self.offset..]
            .iter()
            .take(room - usize::from(hint))
        {
            rows.push(clip(line, columns));
        }
        if hint {
            rows.push(clip("PgUp/PgDn scroll", columns));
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
        });
    }
    Some(Files {
        root: Some(directory),
        branch: branch.into(),
        changes,
        ..Files::default()
    })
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
    use crate::editor::width;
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

    fn repo() -> TempDir {
        let dir = tempdir().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        dir
    }

    fn panel(files: &Files) -> String {
        files.rows(60, 12).join("\n")
    }

    #[test]
    fn scans_from_a_subdirectory_and_previews_only_on_enter() {
        let dir = repo();
        let root = dir.path();
        let sub = root.join("src");
        fs::create_dir(&sub).unwrap();
        assert_eq!(Files::scan(root).summary(), "main  0 changed");
        fs::write(root.join("a.txt"), "first body").unwrap();
        fs::write(sub.join("b file"), "one\ntwo\nthree").unwrap();
        let mut files = Files::scan(&sub);
        assert_eq!(files.summary(), "main  2 changed");
        let rows = panel(&files);
        assert!(rows.contains("Enter") && rows.contains("> ?? a.txt"));
        assert!(!rows.contains("first body"));
        files.open();
        fs::remove_file(root.join("a.txt")).unwrap();
        assert!(panel(&files).contains("first body"));
        files.select(1);
        let rows = panel(&files);
        assert!(rows.contains("> ?? src/b file") && !rows.contains("first body"));
        assert!(!rows.contains("three"));
        files.open();
        let narrow = files.rows(18, 6).join("\n");
        assert!(narrow.contains("-- b file") && narrow.contains("PgUp"));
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
        assert_eq!(files.summary(), "main  1 changed");
        files.open();
        let rows = panel(&files);
        assert!(rows.contains("new") && rows.contains("code"));
        assert!(!rows.contains("old"));
        for (w, h) in [(0, 3), (3, 0), (1, 1), (8, 3), (13, 5), (40, 12)] {
            let rows = files.rows(w, h);
            assert!(rows.len() <= h);
            assert!(
                rows.iter()
                    .all(|r| width(r) <= w && !r.contains(char::is_control))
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
        assert_eq!(files.summary(), "main  2 changed");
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
        fs::write(root.join(".gitattributes"), "file filter=local\n").unwrap();
        fs::write(root.join("file"), "initial").unwrap();
        git(root, &["add", "."]);
        // Same size and an older mtime make Git compare the contents.
        let path = root.join("file");
        fs::write(&path, "changed").unwrap();
        fs::File::open(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        git(root, &["config", "core.fsmonitor", "echo monitor > ran"]);
        let index = fs::read(root.join(".git/index")).unwrap();
        assert_eq!(Files::scan(root).summary(), "main  2 changed");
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
        assert!(rows.contains("> ?? b") && rows.contains("TWO"));
        assert!(!rows.contains("one"));
        fs::remove_file(root.join("b")).unwrap();
        files.refresh(Files::scan(root));
        let rows = panel(&files);
        assert!(rows.contains("> ?? a") && rows.contains("Enter to preview"));
    }
}
