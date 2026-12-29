// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;
use psyche_types::Owner;
use std::{fs, process::Command};

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
}

/// One commit holding `a.rs` and `b.rs`.
fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    fs::write(dir.path().join("a.rs"), "one").unwrap();
    fs::write(dir.path().join("b.rs"), "one").unwrap();
    commit(dir.path());
    dir
}

fn commit(root: &Path) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "work"]);
}

/// Stores the file `staged` and gives its object name.
fn object(root: &Path) -> String {
    let output = Command::new("git")
        .args(["hash-object", "-w", "staged"])
        .current_dir(root)
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: "talk".into(),
    }
}

/// Every file with its content, including those of `.git`.
fn contents(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = vec![];
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let bytes = fs::read(&path).unwrap();
                files.push((path, bytes));
            }
        }
    }
    files.sort();
    files
}

/// Words, then what the agent did, then the end of the run.
async fn turn(project: &Project, words: &str, act: impl FnOnce()) -> Option<String> {
    let mut notes = project.heard(words).await;
    act();
    let ended = EndedIn {
        owner: project.key.owner.clone(),
        session: Some(project.key.name.clone()),
        label: "Answer".into(),
    };
    let cx = Cx {
        utc_offset_min: None,
        now: psyche_types::At(0),
        deadline: psyche_types::At(0),
        cancel: Default::default(),
    };
    Plug::<Ended>::at(project, &ended, &cx).await.unwrap();
    // A person takes longer than the look that follows a run.
    let mut turns = project.turns.lock().await;
    let seen = turns.left.take().unwrap().await.unwrap();
    let (send, again) = oneshot::channel();
    send.send(seen).unwrap();
    turns.left = Some(again);
    assert!(notes.len() <= 1);
    notes.pop().map(|note| {
        assert_eq!((note.from, note.seen), (vec![], Seen::ModelOnly));
        note.text
    })
}

#[tokio::test]
async fn only_what_changed_between_turns_is_told_and_nothing_is_written() {
    let dir = repository();
    let root = dir.path();
    let project = Project::new(key(), root, None);
    assert_eq!(turn(&project, "Hi", || {}).await, None, "a clean project");

    // The agent knows its own work.
    let own = || fs::write(root.join("a.rs"), "the agent's").unwrap();
    assert_eq!(turn(&project, "Edit it", own).await, None);
    assert_eq!(turn(&project, "Thanks", || {}).await, None);

    fs::write(root.join("b.rs"), "the person's").unwrap();
    fs::write(root.join("new.rs"), "new").unwrap();
    git(root, &["add", "a.rs"]);
    let before = contents(root);
    let text = turn(&project, "Go on", || {}).await.unwrap();
    assert!(text.contains("Branch \"main\" at "), "{text}");
    assert!(text.contains("Staged (1): \"a.rs\"\n"), "{text}");
    assert!(text.contains("Not staged (1): \"b.rs\"\n"), "{text}");
    assert!(text.contains("Untracked (1): \"new.rs\"\n"), "{text}");
    assert!(
        text.contains("Changed since your last turn (3): "),
        "{text}"
    );
    assert!(text.starts_with("[Background note from the app."), "{text}");
    assert!(text.len() < 900, "{text}");
    let lower = text.to_lowercase();
    for scene in [
        "cafe",
        "garden",
        "courtyard",
        "village",
        "companion",
        "friend",
    ] {
        assert!(!lower.contains(scene), "{scene}: {text}");
    }
    for _ in 0..3 {
        assert_eq!(turn(&project, "Again", || {}).await, None);
    }
    assert_eq!(contents(root), before, "the check wrote to the project");

    // More edits to a file that was already pending count too.
    fs::write(root.join("b.rs"), "the person's second thought").unwrap();
    let text = turn(&project, "Go on", || {}).await.unwrap();
    assert!(text.contains("Changed since your last turn (1): \"b.rs\"\n"));

    // The host drops a note equal to the last one, so these must differ.
    fs::write(root.join("b.rs"), "the person's third and last thought").unwrap();
    let third = turn(&project, "Go on", || {}).await.unwrap();
    assert_ne!(third, text);

    // A restart does not repeat the state that was told last.
    let restarted = Project::new(key(), root, Some(third.clone()));
    assert_eq!(turn(&restarted, "Hi", || {}).await, None);
    let restarted = Project::new(key(), root, Some(text));
    assert!(turn(&restarted, "Hi", || {}).await.is_some());

    // So does another staged version behind the same file.
    let staged = |content: &str| {
        fs::write(root.join("staged"), content).unwrap();
        git(
            root,
            &[
                "update-index",
                "--cacheinfo",
                &format!("100644,{},a.rs", object(root)),
            ],
        );
        fs::remove_file(root.join("staged")).unwrap();
    };
    staged("first");
    turn(&project, "Go on", || {}).await.unwrap();
    staged("second");
    let text = turn(&project, "Go on", || {}).await.unwrap();
    assert!(text.contains("Changed since your last turn (1): \"a.rs\"\n"));

    commit(root);
    let text = turn(&project, "Go on", || {}).await.unwrap();
    assert!(text.contains("No uncommitted changes."), "{text}");
    assert!(text.contains("At the end of your last turn: Branch \"main\" at "));
    assert!(text.contains("\"b.rs\" (no longer pending)"), "{text}");
}

#[tokio::test]
async fn an_edit_inside_a_new_directory_is_told_by_file_name() {
    let dir = repository();
    let root = dir.path();
    fs::write(root.join(".gitignore"), "*.log").unwrap();
    commit(root);
    for path in ["new/deep/x.rs", "node_modules/m/index.js"] {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "one").unwrap();
    }
    let project = Project::new(key(), root, None);
    let text = turn(&project, "Hi", || {}).await.unwrap();
    assert!(text.contains("Untracked (2): "), "{text}");
    assert!(text.contains("\"node_modules/\"") && text.contains("\"new/deep/x.rs\""));

    fs::write(root.join("new/deep/x.rs"), "longer").unwrap();
    let text = turn(&project, "Go on", || {}).await.unwrap();
    let changed = "Changed since your last turn (1): \"new/deep/x.rs\"\n";
    assert!(text.contains(changed), "{text}");
    fs::write(root.join("new/deep/x.log"), "ignored").unwrap();
    assert_eq!(turn(&project, "Again", || {}).await, None);
}

#[tokio::test]
async fn unfinished_work_is_told_at_the_first_words() {
    let dir = repository();
    let root = dir.path();
    git(root, &["checkout", "-q", "-b", "other"]);
    fs::write(root.join("a.rs"), "theirs").unwrap();
    commit(root);
    git(root, &["checkout", "-q", "main"]);
    fs::write(root.join("a.rs"), "ours").unwrap();
    commit(root);
    let merge = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["merge", "-q", "other"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(!merge.status.success());
    let text = turn(&Project::new(key(), root, None), "Hi", || {})
        .await
        .unwrap();
    assert!(text.contains("Unfinished merge."), "{text}");
    assert!(text.contains("Conflicts (1): \"a.rs\"\n"), "{text}");
    assert!(!text.contains("last turn"), "{text}");
}

#[tokio::test]
async fn a_plain_folder_tells_changes_without_a_repository() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("src/target")).unwrap();
    fs::write(root.join("src/old.txt"), "one").unwrap();
    fs::write(root.join("gone.txt"), "one").unwrap();
    let project = Project::new(key(), root, None);
    assert_eq!(turn(&project, "Hi", || {}).await, None);
    assert_eq!(turn(&project, "Again", || {}).await, None);

    fs::write(root.join("src/old.txt"), "longer").unwrap();
    fs::write(root.join("src/target/built"), "generated").unwrap();
    fs::remove_file(root.join("gone.txt")).unwrap();
    let text = turn(&project, "Go on", || {}).await.unwrap();
    let changed = "\nChanged since your last turn (2): \"src/old.txt\", \"gone.txt\" (deleted)\n";
    assert!(text.contains(changed), "{text}");
    assert!(!text.contains("Branch") && !text.contains("uncommitted"));
    assert_eq!(turn(&project, "Again", || {}).await, None);

    let missing = Project::new(key(), &root.join("missing"), None);
    assert_eq!(turn(&missing, "Hi", || {}).await, None);
}

#[tokio::test]
async fn words_during_a_run_are_silent_and_a_repeated_question_gets_the_same_answer() {
    let dir = repository();
    fs::write(dir.path().join("a.rs"), "pending").unwrap();
    let project = Project::new(key(), dir.path(), None);
    let first = project.heard("Start").await;
    assert_eq!(first.len(), 1);
    fs::write(dir.path().join("b.rs"), "by the agent").unwrap();
    assert_eq!(project.heard("Also this").await, []);
    assert_eq!(project.heard("Start").await, first);
}

#[tokio::test]
async fn another_conversation_gets_nothing() {
    let dir = repository();
    fs::write(dir.path().join("a.rs"), "pending").unwrap();
    let project = Project::new(key(), dir.path(), None);
    let input = HeardIn {
        owner: key().owner,
        session: "delegated".into(),
        words: "Hi".into(),
    };
    let cx = Cx {
        utc_offset_min: None,
        now: psyche_types::At(0),
        deadline: psyche_types::At(0),
        cancel: Default::default(),
    };
    let notes = Plug::<Heard>::at(&project, &input, &cx).await.unwrap();
    assert_eq!(notes, []);
    assert_eq!(project.heard("Hi").await.len(), 1);
}

#[test]
fn a_repository_cannot_make_the_check_run_a_program() {
    if rustix::process::geteuid().is_root() {
        return; // The limit does not bind root, so the product skips the check.
    }
    let dir = repository();
    let root = dir.path();
    let trap = format!("touch '{}'; cat", root.join("ran").display());
    for name in ["filter.trap.clean", "filter.trap.process", "core.fsmonitor"] {
        git(root, &["config", name, &trap]);
    }
    fs::write(root.join(".gitattributes"), "* filter=trap").unwrap();
    // The same size makes git compare the content, which needs the filter.
    fs::write(root.join("a.rs"), "two").unwrap();
    let found = look(root).unwrap();
    assert!(found.files.contains_key("a.rs"), "{found:?}");
    assert!(!root.join("ran").exists());
}

#[test]
fn only_the_working_folder_and_its_own_repository_are_read() {
    let outer = repository();
    let root = outer.path();
    fs::create_dir(root.join("part")).unwrap();
    fs::write(root.join("part/in.rs"), "one").unwrap();
    commit(root);
    fs::write(root.join("part/in.rs"), "pending").unwrap();
    fs::write(root.join("a.rs"), "pending").unwrap();
    let names =
        |folder: &Path| -> Vec<String> { look(folder).unwrap().files.into_keys().collect() };
    assert_eq!(names(&root.join("part")), ["in.rs"]);

    // A folder that the repository around it does not know is on its own.
    fs::create_dir(root.join("scratch")).unwrap();
    fs::write(root.join("scratch/x"), "one").unwrap();
    let scratch = look(&root.join("scratch")).unwrap();
    assert_eq!(scratch.repository, None);
    assert!(scratch.files.contains_key("x"));

    // A linked worktree is known to its repository. A forged link is not.
    let linked = tempfile::tempdir().unwrap();
    let tree = linked.path().join("tree");
    git(root, &["worktree", "add", "-q", tree.to_str().unwrap()]);
    let branch = look(&tree).unwrap().repository.unwrap().branch;
    assert_eq!(branch.as_deref(), Some("tree"));
    let forged = tempfile::tempdir().unwrap();
    let link = format!("gitdir: {}", root.join(".git").display());
    fs::write(forged.path().join(".git"), link).unwrap();
    assert_eq!(look(forged.path()).unwrap().repository, None);
}

#[test]
fn long_lists_and_names_stay_short() {
    let dir = repository();
    for n in 0..30 {
        fs::write(dir.path().join(format!("{n}{}", "x".repeat(200))), "").unwrap();
    }
    let text = briefing(&look(dir.path()).unwrap(), None).unwrap();
    assert!(text.contains("Untracked (30): ") && text.contains("…\" and 22 more\n"));
    assert!(text.len() < 2_000, "{}", text.len());
}

#[test]
fn a_world_product_has_no_check_unless_it_asks() {
    let engines = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    let default = engines(&["pieria", "moirai"]);
    let cradle = engines(&["cradle"]);
    assert!(wanted(None, "psyche", &default, false));
    assert!(!wanted(None, "psyche", &default, true), "left out by name");
    assert!(wanted(None, "psyche", &cradle, true));
    assert!(!wanted(Some(false), "psyche", &cradle, true));
    for selected in [false, true] {
        assert!(!wanted(None, "elsewhere", &cradle, selected));
        assert!(wanted(Some(true), "elsewhere", &cradle, selected));
    }
}
