use super::*;
use std::cell::Cell;
use std::fs;

// Make the second writer run only after staging, without timing the filesystem.
thread_local! {
    static SAVE: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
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
        fs::remove_dir_all(&self.0).unwrap();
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
    let (dir, name) = parent(&path, false).unwrap();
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
    assert!(File::options().write(true).open(&path).is_err());
    let written = write(&path, "draft");
    let edited = edit(&path, &[("draft", "edited")]);
    assert!(
        written.is_err() && edited.is_err(),
        "{written:?}, {edited:?}"
    );
    assert_eq!(fs::metadata(&path).unwrap().ino(), ino);
    assert_eq!(fs::read_to_string(path).unwrap(), "draft");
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
    assert_eq!(
        search(&folder.0, "absent", true).unwrap(),
        "[Skipped 2 unreadable paths]"
    );
    let hits = search(&folder.0, "needle", false).unwrap();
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
    fs::set_permissions(denied, Permissions::from_mode(0o000)).unwrap();
    fs::write(folder.path("z"), "é".repeat(MAX_BYTES / 2)).unwrap();
    let text = search(&folder.0, "é", false).unwrap();
    assert!(text.len() <= MAX_BYTES);
    assert!(text.starts_with(&format!("{}:1:é", folder.path("z"))));
    assert!(text.ends_with(&format!("{}\n[Skipped 1 unreadable path]", notice())));
}

#[test]
fn find_and_grep_keep_accessible_siblings_of_a_locked_folder() {
    let folder = Folder::new();
    let locked = folder.path("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(folder.path("visible.txt"), "needle").unwrap();
    fs::set_permissions(&locked, Permissions::from_mode(0o000)).unwrap();
    let names = search(&folder.0, ".txt", true);
    let lines = search(&folder.0, "needle", false);
    fs::set_permissions(locked, Permissions::from_mode(0o700)).unwrap();
    let path = folder.path("visible.txt");
    assert_eq!(
        names.unwrap(),
        format!("{path}\n[Skipped 1 unreadable path]")
    );
    assert_eq!(
        lines.unwrap(),
        format!("{path}:1:needle\n[Skipped 1 unreadable path]")
    );
}
