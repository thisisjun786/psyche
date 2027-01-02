use super::*;
use std::cell::Cell;
use std::fs;

// Run a second writer at an exact boundary without timing the filesystem.
thread_local! {
    static SAVE: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
    static BEFORE_OPEN: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
    static AFTER_ROW: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
    static BEFORE_CHILD: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
    static AFTER_CLAIM: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
    /// How the file system refuses to rename without replacing.
    pub(super) static REFUSED: Cell<Option<i32>> = const { Cell::new(None) };
    pub(super) static ELAPSED: Cell<u64> = const { Cell::new(0) };
}

pub(super) fn after_row() {
    if let Some(change) = AFTER_ROW.take() {
        change();
    }
}

pub(super) fn before_child() {
    if let Some(change) = BEFORE_CHILD.take() {
        change();
    }
}

pub(super) fn after_claim() {
    if let Some(change) = AFTER_CLAIM.take() {
        change();
    }
}

fn expire() {
    ELAPSED.set(120);
}

pub(super) fn before_open() {
    if let Some(change) = BEFORE_OPEN.take() {
        change();
    }
}

pub(super) fn after_staging() {
    if let Some(save) = SAVE.take() {
        save();
    }
}

struct Folder(String);

impl Folder {
    fn new() -> Self {
        let path = format!(".file-changes-{:016x}", RandomState::new().hash_one(()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self, leaf: &str) -> String {
        format!("{}/{leaf}", self.0)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        SAVE.take();
        BEFORE_OPEN.take();
        AFTER_ROW.take();
        BEFORE_CHILD.take();
        AFTER_CLAIM.take();
        REFUSED.set(None);
        ELAPSED.set(0);
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn deadline_stops_find_and_grep_with_the_completed_row() {
    for names in [true, false] {
        let folder = Folder::new();
        let first = folder.path("a.log");
        fs::write(&first, "hit\nhit again").unwrap();
        fs::write(folder.path("b.log"), "hit").unwrap();
        AFTER_ROW.set(Some(Box::new(expire)));
        let output = search_output(
            &folder.0,
            if names { ".log" } else { "hit" },
            names,
            Reach::Session,
        )
        .unwrap();
        let row = if names {
            first
        } else {
            format!("{first}:1:hit")
        };
        assert_eq!(
            output,
            format!("[Partial output: 120 s time limit reached]\n{row}")
        );
    }
}

#[test]
fn deadline_before_rename_preserves_existing_and_absent_destinations() {
    for action in ["edit", "overwrite", "create"] {
        let folder = Folder::new();
        let path = folder.path("notes");
        if action != "create" {
            fs::write(&path, "original").unwrap();
        }
        SAVE.set(Some(Box::new(expire)));
        let outcome = if action == "edit" {
            edit(&path, &[("original", "replacement")])
        } else {
            write(&path, "replacement")
        };
        assert!(outcome.unwrap_err().contains("120 s time limit"));
        if action == "create" {
            assert!(!std::path::Path::new(&path).exists());
        } else {
            assert_eq!(fs::read_to_string(&path).unwrap(), "original");
        }
        assert_eq!(
            fs::read_dir(&folder.0).unwrap().count(),
            usize::from(action != "create")
        );
    }
}

#[test]
fn deadline_expiring_at_open_stops_read_and_edit() {
    for editing in [false, true] {
        let folder = Folder::new();
        let path = folder.path("file");
        fs::write(&path, "first\nsecond").unwrap();
        BEFORE_OPEN.set(Some(Box::new(expire)));
        let outcome = if editing {
            edit(&path, &[("first", "new")])
        } else {
            read(&path, 2, 1)
        };
        assert!(outcome.unwrap_err().contains("120 s time limit"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "first\nsecond");
    }
}

#[test]
fn capped_read_keeps_the_cut_at_the_end() {
    let folder = Folder::new();
    let path = folder.path("long");
    let source = format!(
        "ordinary words {}",
        "synthetic-hidden-value-0123456789 ".repeat(MAX_BYTES / 30)
    );
    fs::write(&path, &source).unwrap();
    let result = read(&path, 1, 1).unwrap();
    assert!(result.starts_with("[Partial output:"));
    let (header, payload) = result.split_once('\n').unwrap();
    assert!(header.contains("[next offset: 2]"));
    assert!(payload.len() > MAX_BYTES - 256 && source.starts_with(payload));
    assert!(result.len() <= MAX_BYTES);
}

#[test]
fn capped_grep_keeps_the_cut_at_the_end() {
    let folder = Folder::new();
    let path = folder.path("log");
    let source = format!(
        "hit {}",
        "synthetic-hidden-value-0123456789 ".repeat(MAX_BYTES / 30)
    );
    fs::write(&path, &source).unwrap();
    let result = search(&path, "hit", false).unwrap();
    assert!(result.starts_with("[Partial output:"));
    let (_, row) = result.split_once('\n').unwrap();
    let payload = row.strip_prefix(&format!("{path}:1:")).unwrap();
    let (shown, rest) = payload.split_once("[… ").unwrap();
    assert!(shown.len() == WIDTH && source.starts_with(shown));
    assert_eq!(
        rest,
        format!("{} bytes of this line left out]", MAX_BYTES - WIDTH)
    );
}

#[test]
fn grep_shows_the_match_of_a_very_long_line_and_passes_generated_files_by() {
    let folder = Folder::new();
    let long = format!("{}needle{}", "가".repeat(40_000), "나".repeat(40_000));
    fs::write(folder.path("data.json"), format!("needle\n{long}\n")).unwrap();
    for name in ["logo.svg", "LOGO.SVG2.svg", "app.min.js", "app.js.map"] {
        fs::write(folder.path(name), &long).unwrap();
    }
    fs::write(folder.path("map.rs"), "needle").unwrap();
    let found = search(&folder.0, "needle", false).unwrap();
    let rows: Vec<_> = found.lines().collect();
    assert_eq!(rows.len(), 3, "{}", found.len());
    assert!(rows[0].ends_with("data.json:1:needle") && rows[2].ends_with("map.rs:1:needle"));
    assert!(rows[1].contains("가needle나") && rows[1].len() < WIDTH + 200);
    assert_eq!(rows[1].matches("bytes of this line left out]").count(), 2);
    // A file that is named is searched, and its name is still found.
    let svg = folder.path("logo.svg");
    assert!(search(&svg, "needle", false).unwrap().contains("needle나"));
    assert_eq!(search(&folder.0, "logo.svg", true).unwrap(), svg);
    for (at, line) in [(0, "a".repeat(5_000)), (4_999, "a".repeat(5_000))] {
        let (before, shown, after) = clip(&line, at);
        assert_eq!(shown.len(), WIDTH);
        assert!(before.is_empty() != after.is_empty());
    }
}

#[test]
fn a_later_file_cannot_bury_an_incomplete_matching_line() {
    let folder = Folder::new();
    let first = folder.path("a");
    let mut source = "x".repeat(MAX_BYTES - 12);
    source.push_str("\nhit partial-value\n");
    fs::write(&first, &source).unwrap();
    fs::write(folder.path("b"), "hit later").unwrap();
    let result = search(&folder.0, "hit", false).unwrap();
    assert!(
        result.ends_with(&format!("{first}:2:hit partial")),
        "{result}"
    );
}

fn append_on_open(path: &str) {
    let mut writer = File::options().append(true).open(path).unwrap();
    BEFORE_OPEN.set(Some(Box::new(move || {
        writer.write_all(b"new entry\n").unwrap()
    })));
}

#[test]
fn read_accepts_an_append_between_stat_and_open() {
    let folder = Folder::new();
    let path = folder.path("live.log");
    fs::write(&path, "initial\n").unwrap();
    append_on_open(&path);
    assert_eq!(read(&path, 1, usize::MAX).unwrap(), "initial\nnew entry\n");
}

#[test]
fn grep_accepts_an_append_and_continues_to_siblings() {
    let folder = Folder::new();
    let log = folder.path("live.log");
    let sibling = folder.path("other.log");
    fs::write(&log, "initial\n").unwrap();
    fs::write(&sibling, "other entry\n").unwrap();
    append_on_open(&log);
    assert_eq!(
        search(&folder.0, "entry", false).unwrap(),
        format!("{log}:2:new entry\n{sibling}:1:other entry")
    );
}

#[test]
fn readers_still_reject_a_different_inode_between_stat_and_open() {
    for grep in [false, true] {
        let folder = Folder::new();
        let path = folder.path("live.log");
        let other = folder.path("replacement");
        fs::write(&path, "initial").unwrap();
        fs::write(&other, "changed").unwrap();
        let destination = path.clone();
        BEFORE_OPEN.set(Some(Box::new(move || {
            fs::rename(other, destination).unwrap()
        })));
        let result = if grep {
            search(&path, "changed", false)
        } else {
            read(&path, 1, usize::MAX)
        };
        assert!(result.unwrap_err().contains("changed"));
    }
}

#[test]
fn find_lists_a_mode_zero_file_without_opening_it() {
    let folder = Folder::new();
    let path = folder.path("locked.txt");
    fs::write(&path, "needle").unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o000)).unwrap();
    BEFORE_OPEN.set(Some(Box::new(|| panic!("find opened a regular file"))));
    assert_eq!(search(&folder.0, "locked.txt", true).unwrap(), path);
    assert!(BEFORE_OPEN.take().is_some());
    let hits = search(&folder.0, "needle", false).unwrap();
    if permission_denied(File::open(&path)) {
        assert_eq!(hits, "[Skipped 1 unreadable path]");
    } else {
        assert_eq!(hits, format!("{path}:1:needle"));
    }
}

fn permission_denied<T>(attempt: io::Result<T>) -> bool {
    match attempt {
        Err(e) => {
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
            true
        }
        Ok(_) => {
            eprintln!("File mode did not deny access (e.g. root). Checking privileged behavior.");
            false
        }
    }
}

fn concurrent_save(operation: fn(&str) -> Result<String, String>, saved: &'static str) {
    let folder = Folder::new();
    let path = folder.path("notes");
    fs::write(&path, "draft").unwrap();
    let writer = File::options().write(true).open(&path).unwrap();
    // Give an equal-size save a distinct mtime even on a coarse clock.
    writer
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000))
        .unwrap();
    let ino = writer.metadata().unwrap().ino();
    SAVE.set(Some(Box::new(move || {
        (&writer).write_all(saved.as_bytes()).unwrap();
    })));
    let outcome = operation(&path);
    assert_eq!(fs::read_to_string(&path).unwrap(), saved, "{outcome:?}");
    assert_eq!(fs::metadata(&path).unwrap().ino(), ino);
    assert!(outcome.unwrap_err().contains("changed"));
    assert_eq!(ls(&folder.0).unwrap(), "notes");
}

#[test]
fn edit_preserves_an_in_place_save() {
    concurrent_save(|path| edit(path, &[("draft", "edited")]), "person saved");
    concurrent_save(|path| edit(path, &[("draft", "edited")]), "saved");
}

#[test]
fn write_preserves_an_in_place_save() {
    concurrent_save(|path| write(path, "replacement"), "person saved");
    concurrent_save(|path| write(path, "replacement"), "saved");
}

#[test]
fn each_subsecond_timestamp_can_invalidate_the_original() {
    let folder = Folder::new();
    let path = folder.path("draft");
    fs::write(&path, "original").unwrap();
    let (dir, name) = parent(&path, false, Reach::Session).unwrap();
    let before = stat(&dir, &name).unwrap();
    let mut after = before;
    after.st_mtime_nsec ^= 1;
    assert!(unchanged(&before, &after).is_err());
    after = before;
    after.st_ctime_nsec ^= 1;
    assert!(unchanged(&before, &after).is_err());
}

#[test]
fn read_only_files_survive_both_replacements() {
    let folder = Folder::new();
    let path = folder.path("locked");
    fs::write(&path, "draft").unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o444)).unwrap();
    let ino = fs::metadata(&path).unwrap().ino();
    let denied = permission_denied(File::options().write(true).open(&path));
    let written = write(&path, "draft");
    let edited = edit(&path, &[("draft", "edited")]);
    if denied {
        assert!(
            written.is_err() && edited.is_err(),
            "{written:?}, {edited:?}"
        );
        assert_eq!(fs::metadata(&path).unwrap().ino(), ino);
        assert_eq!(fs::read_to_string(path).unwrap(), "draft");
    } else {
        written.unwrap();
        edited.unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), "edited");
    }
    assert_eq!(ls(&folder.0).unwrap(), "locked");
}

#[test]
fn grep_keeps_matches_around_unreadable_paths() {
    let folder = Folder::new();
    for leaf in ["a", "b", "d", "z"] {
        fs::write(folder.path(leaf), "needle").unwrap();
    }
    for leaf in ["b", "d"] {
        fs::set_permissions(folder.path(leaf), Permissions::from_mode(0o000)).unwrap();
    }
    assert_eq!(search(&folder.0, "absent", true).unwrap(), "");
    let denied = permission_denied(File::open(folder.path("b")));
    let missing = search(&folder.0, "absent", false).unwrap();
    let hits = search(&folder.0, "needle", false).unwrap();
    if !denied {
        assert!(missing.is_empty());
        assert_eq!(
            hits,
            ["a", "b", "d", "z"]
                .map(|name| format!("{}:1:needle", folder.path(name)))
                .join("\n")
        );
        return;
    }
    assert_eq!(missing, "[Skipped 2 unreadable paths]");
    assert_eq!(
        hits,
        format!(
            "{}:1:needle\n{}:1:needle\n[Skipped 2 unreadable paths]",
            folder.path("a"),
            folder.path("z")
        )
    );
}

#[test]
fn skipped_count_and_partial_notice_fit_in_one_utf8_result() {
    let folder = Folder::new();
    let denied = folder.path("a");
    fs::write(&denied, "private").unwrap();
    fs::set_permissions(&denied, Permissions::from_mode(0o000)).unwrap();
    let line = "é".repeat(500);
    fs::write(
        folder.path("z"),
        format!("{line}\n").repeat(MAX_BYTES / 1001),
    )
    .unwrap();
    let text = search(&folder.0, "é", false).unwrap();
    assert!(text.len() <= MAX_BYTES);
    assert!(text.ends_with('é'));
    if permission_denied(File::open(denied)) {
        assert!(text.starts_with(&format!(
            "{}\n[Skipped 1 unreadable path]\n{}:1:é",
            notice(),
            folder.path("z")
        )));
    } else {
        assert!(text.starts_with(&format!("{}\n{}:1:é", notice(), folder.path("z"))));
    }
}

#[test]
fn find_and_grep_keep_accessible_siblings_of_a_locked_folder() {
    let folder = Folder::new();
    let locked = folder.path("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(folder.path("visible.txt"), "needle").unwrap();
    fs::set_permissions(&locked, Permissions::from_mode(0o000)).unwrap();
    let denied = permission_denied(fs::read_dir(&locked));
    let names = search(&folder.0, ".txt", true);
    let lines = search(&folder.0, "needle", false);
    fs::set_permissions(locked, Permissions::from_mode(0o700)).unwrap();
    let path = folder.path("visible.txt");
    if !denied {
        assert_eq!(names.unwrap(), path);
        assert_eq!(lines.unwrap(), format!("{path}:1:needle"));
        return;
    }
    assert_eq!(
        names.unwrap(),
        format!("{path}\n[Skipped 1 unreadable path]")
    );
    assert_eq!(
        lines.unwrap(),
        format!("{path}:1:needle\n[Skipped 1 unreadable path]")
    );
}

/// Files that a build removes while a tool looks at their folder.
fn three() -> (Folder, [String; 3]) {
    let folder = Folder::new();
    let paths = ["a.txt", "b.txt", "c.txt"].map(|leaf| folder.path(leaf));
    for path in &paths {
        fs::write(path, "needle").unwrap();
    }
    (folder, paths)
}

#[test]
fn a_file_that_vanishes_after_the_listing_leaves_the_other_results() {
    for names in [true, false] {
        let (folder, [a, b, c]) = three();
        AFTER_ROW.set(Some(Box::new(move || fs::remove_file(b).unwrap())));
        let found = search(&folder.0, if names { ".txt" } else { "needle" }, names).unwrap();
        let row = |path| {
            if names {
                path
            } else {
                format!("{path}:1:needle")
            }
        };
        assert_eq!(found, [row(a), row(c)].join("\n"));
    }
    let (folder, [_, b, _]) = three();
    AFTER_ROW.set(Some(Box::new(move || fs::remove_file(b).unwrap())));
    assert_eq!(ls(&folder.0).unwrap(), "a.txt\nc.txt");
}

#[test]
fn a_file_that_vanishes_between_two_looks_leaves_the_other_results() {
    // Right before it is opened.
    let (folder, [a, b, c]) = three();
    BEFORE_OPEN.set(Some(Box::new(move || fs::remove_file(a).unwrap())));
    let found = search(&folder.0, "needle", false).unwrap();
    assert_eq!(found, format!("{b}:1:needle\n{c}:1:needle"));
    // Right after the folder names it, in whichever order it lists its files.
    let (folder, paths) = three();
    BEFORE_CHILD.set(Some(Box::new(move || {
        paths.iter().for_each(|path| fs::remove_file(path).unwrap());
    })));
    assert_eq!(search(&folder.0, ".txt", true).unwrap(), "");
}

#[test]
fn a_folder_that_vanishes_is_skipped_but_a_named_place_must_exist() {
    let (folder, [a, _, _]) = three();
    let inner = folder.path("z");
    fs::create_dir(&inner).unwrap();
    AFTER_ROW.set(Some(Box::new(move || fs::remove_dir(inner).unwrap())));
    assert!(search(&folder.0, ".txt", true).unwrap().starts_with(&a));
    for names in [true, false] {
        for gone in [folder.path("absent"), folder.path("absent/")] {
            assert!(search(&gone, "needle", names).is_err());
        }
    }
    assert!(ls(&folder.path("absent")).is_err());
}

#[test]
fn a_new_file_appears_where_the_system_cannot_rename_without_replacing() {
    for code in [libc::EINVAL, libc::ENOTSUP, libc::EOPNOTSUPP, libc::ENOSYS] {
        let folder = Folder::new();
        REFUSED.set(Some(code));
        let path = folder.path("new/notes");
        write(&path, "plums").unwrap();
        write(&path, "pears").unwrap();
        edit(&path, &[("pears", "figs")]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "figs");
        // The same mode as any new file, and nothing beside it.
        fs::write(folder.path("plain"), "").unwrap();
        let mode = |path: &str| fs::metadata(path).unwrap().mode();
        assert_eq!(mode(&path), mode(&folder.path("plain")));
        assert_eq!(ls(&folder.path("new")).unwrap(), "notes");
    }
    // Any other refusal is one.
    let folder = Folder::new();
    REFUSED.set(Some(libc::EACCES));
    assert!(write(&folder.path("notes"), "plums").is_err());
    assert_eq!(ls(&folder.0).unwrap(), "");
}

#[test]
fn without_that_rename_a_file_of_another_program_still_stays() {
    let folder = Folder::new();
    let path = folder.path("notes");
    REFUSED.set(Some(libc::ENOTSUP));
    // It comes before the name is taken.
    let theirs = path.clone();
    SAVE.set(Some(Box::new(move || fs::write(theirs, "theirs").unwrap())));
    assert!(write(&path, "ours").is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "theirs");
    fs::remove_file(&path).unwrap();
    // It is written, or put in place, right after.
    for moved in [false, true] {
        let (theirs, other) = (path.clone(), folder.path("other"));
        AFTER_CLAIM.set(Some(Box::new(move || {
            let to = if moved { &other } else { &theirs };
            fs::write(to, "theirs").unwrap();
            if moved {
                fs::rename(other, theirs).unwrap();
            }
        })));
        assert!(write(&path, "ours").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "theirs");
        assert_eq!(ls(&folder.0).unwrap(), "notes");
        fs::remove_file(&path).unwrap();
    }
}

#[test]
fn a_tilde_names_the_home_folder_and_never_one_in_the_project() {
    let home = || Some(std::path::PathBuf::from("/home/jo"));
    for (path, place) in [
        ("~", "/home/jo"),
        ("~/", "/home/jo/"),
        ("~/notes/a.md", "/home/jo/notes/a.md"),
        // These are names like any other.
        ("~draft", "~draft"),
        ("~$report.docx", "~$report.docx"),
        ("./~/a", "./~/a"),
        ("notes/~/a", "notes/~/a"),
        ("a~", "a~"),
        ("/~/a", "/~/a"),
    ] {
        assert_eq!(in_home(path, home).unwrap(), place);
    }
    assert!(in_home("~/a", || None).unwrap_err().contains("home folder"));
    // The session folder is not the home folder, so a contained tool refuses.
    let refused = write("~/psyche-test-never-written", "x").unwrap_err();
    assert!(
        refused.contains("outside the session directory"),
        "{refused}"
    );
    assert!(!std::path::Path::new("~").exists());
}
