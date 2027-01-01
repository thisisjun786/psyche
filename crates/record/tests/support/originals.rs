// SPDX-License-Identifier: AGPL-3.0-only
//! Random lives of several conversations that share files. After every step the
//! folder holds the files that some journal still names, and nothing else.
use super::*;
use proptest::{collection::vec, prelude::*};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    thread,
};

/// Few, so that conversations share them. The last one fills several parts of
/// a streamed read.
const FILES: u8 = 4;

fn contents(file: u8) -> Vec<u8> {
    let mut bytes = format!("%PDF-1.7 plan {file}").into_bytes();
    bytes.resize(bytes.len() + usize::from(file) * 50_000, file);
    bytes
}

fn digest(file: u8) -> String {
    let digest = Sha256::digest(contents(file));
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn plan(file: u8) -> Attachment {
    attachment(&format!("{file}.pdf"), &contents(file))
}

#[derive(Clone, Debug)]
enum Step {
    Say(u8),
    Read(u8),
    /// Attach the files of an earlier line again.
    LookBack(usize),
    Fork,
    Withdraw(usize),
    /// The process ends between the file and its message.
    Interrupt(u8),
    Reopen,
    Backup,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        4 => (0..FILES).prop_map(Step::Say),
        2 => (0..FILES).prop_map(Step::Read),
        3 => any::<usize>().prop_map(Step::LookBack),
        2 => Just(Step::Fork),
        3 => any::<usize>().prop_map(Step::Withdraw),
        1 => (0..FILES).prop_map(Step::Interrupt),
        1 => Just(Step::Reopen),
        1 => Just(Step::Backup),
    ]
}

/// A line that brought a file, and the line that it repeats.
#[derive(Clone)]
struct Brought {
    source: SourceRef,
    file: u8,
    from: Option<usize>,
}

struct World {
    db: Sessions,
    open: BTreeMap<String, Session<SessionStore>>,
    /// The lines that each conversation holds, its own and inherited ones.
    held: BTreeMap<String, Vec<usize>>,
    lines: Vec<Brought>,
    withdrawn: BTreeSet<usize>,
    interrupted: bool,
}

impl World {
    async fn session(&mut self, name: &str) -> &mut Session<SessionStore> {
        if !self.open.contains_key(name) {
            let session = if self.held.contains_key(name) {
                resume(&self.db, name).await
            } else {
                self.held.insert(name.into(), vec![]);
                create(&self.db, name).await
            };
            self.interrupted = false;
            self.open.insert(name.into(), session);
        }
        self.open.get_mut(name).unwrap()
    }

    fn brought(&mut self, name: &str, source: SourceRef, file: u8, from: Option<usize>) {
        self.held.get_mut(name).unwrap().push(self.lines.len());
        self.lines.push(Brought { source, file, from });
    }

    /// The hashes that lines still name once `withdrawn` are gone.
    fn expected(&self, lines: usize) -> Vec<String> {
        let gone = |at: &usize| self.withdrawn.contains(at);
        let stays =
            |(at, line): &(usize, &Brought)| !gone(at) && !line.from.as_ref().is_some_and(gone);
        let lines = self.lines[..lines].iter().enumerate().filter(stays);
        let files: BTreeSet<_> = lines.map(|(_, line)| digest(line.file)).collect();
        files.into_iter().collect()
    }

    async fn result(&mut self, name: &str, tool: &str, file: u8, from: Option<usize>) {
        let at = self.lines.len();
        let quoted = from.map(|line| self.lines[line].source.clone());
        let session = self.session(name).await;
        // No two results have the same text, which a withdrawal would remove.
        let text = format!("[result {at}]");
        let source = if from.is_some() {
            // It names the file again and saves nothing.
            let file = FileRef {
                sha256: digest(file),
                size: contents(file).len() as u64,
                mime: "application/pdf".into(),
                name: format!("{file}.pdf"),
            };
            result_of(
                session,
                tool,
                vec![file],
                quoted.into_iter().collect(),
                &text,
            )
            .await
        } else {
            let store = session.files().unwrap();
            let (files, hold) = store.put(vec![plan(file)]).await.unwrap();
            let source = result_of(session, tool, files, vec![], &text).await;
            hold.commit();
            source
        };
        self.brought(name, source, file, from);
    }
}

/// Every hash that the journals and saved tails of the owner mention.
fn mentioned(root: &Path) -> BTreeSet<String> {
    let owner = folder(root).parent().unwrap().to_owned();
    let files = fs::read_dir(owner).unwrap().map(|e| e.unwrap().path());
    let texts: Vec<_> = files
        .filter(|path| path.is_file())
        .map(|path| String::from_utf8_lossy(&fs::read(path).unwrap()).into_owned())
        .collect();
    (0..FILES)
        .map(digest)
        .filter(|hash| texts.iter().any(|text| text.contains(hash)))
        .collect()
}

async fn live(steps: Vec<(u8, Step)>) -> Result<(), TestCaseError> {
    let root = tempfile::tempdir().unwrap();
    let mut world = World {
        db: Sessions::at(root.path()),
        open: BTreeMap::new(),
        held: BTreeMap::new(),
        lines: vec![],
        withdrawn: BTreeSet::new(),
        interrupted: false,
    };
    let mut backups = vec![];
    for (at, (name, step)) in steps.into_iter().enumerate() {
        let names: Vec<_> = world.held.keys().cloned().collect();
        let name = match names.get(usize::from(name)) {
            Some(name) => name.clone(),
            None => format!("talk-{at}"),
        };
        world.session(&name).await;
        match step {
            Step::Say(file) => {
                let text = format!("Message {at}.");
                let source = say(world.session(&name).await, &text, plan(file)).await;
                world.brought(&name, source, file, None);
            }
            Step::Read(file) => world.result(&name, "read", file, None).await,
            Step::LookBack(line) => {
                let held = world.held[&name].iter().copied();
                let first: Vec<_> = held.filter(|at| world.lines[*at].from.is_none()).collect();
                if !first.is_empty() {
                    let line = first[line % first.len()];
                    let file = world.lines[line].file;
                    world.result(&name, "look_back", file, Some(line)).await;
                }
            }
            Step::Fork => {
                let last = world.open[&name].items().unwrap().last().unwrap().seq;
                let fork = format!("fork-{at}");
                world.db.fork(&key(&name), last, &fork).await.unwrap();
                let held = world.held[&name].clone();
                world.held.insert(fork, held);
            }
            Step::Withdraw(line) if !world.lines.is_empty() => {
                // It has to reach the journals of the others.
                world.open.retain(|open, _| *open == name);
                let line = line % world.lines.len();
                let source = world.lines[line].source.clone();
                let session = world.session(&name).await;
                session.purge_withdrawals(&[source]).await.unwrap();
                world.withdrawn.insert(line);
                world.interrupted = false;
            }
            Step::Withdraw(_) => {}
            Step::Interrupt(file) => {
                let store = world.open[&name].files().unwrap();
                drop(store.put(vec![plan(file)]).await.unwrap());
                world.interrupted = true;
            }
            Step::Reopen => {
                world.open.clear();
                world.session(&name).await;
            }
            Step::Backup => {
                let backup = world.db.backup_journals().unwrap();
                backups.push((world.lines.len(), serde_json::to_string(&backup).unwrap()));
            }
        }
        let expected = world.expected(world.lines.len());
        prop_assert!(mentioned(root.path()).iter().eq(&expected));
        if world.interrupted {
            let kept = kept(root.path());
            prop_assert!(expected.iter().all(|hash| kept.contains(hash)));
        } else {
            prop_assert_eq!(kept(root.path()), expected);
        }
    }

    // What is left is unchanged, and no backup brings a withdrawn file back.
    let fallen = world
        .withdrawn
        .iter()
        .map(|at| world.lines[*at].source.id.clone());
    let fallen = fallen.collect();
    for (lines, backup) in backups {
        let dest = tempfile::tempdir().unwrap();
        let restored = Sessions::at(dest.path());
        restored
            .restore_journals(serde_json::from_str(&backup).unwrap(), &fallen)
            .unwrap();
        let expected = world.expected(lines);
        prop_assert!(mentioned(dest.path()).iter().eq(&expected));
        prop_assert_eq!(kept(dest.path()), expected);
    }
    let names: Vec<_> = world.held.keys().cloned().collect();
    for name in names {
        let entries = world.db.current(&key(&name)).unwrap().items;
        let store = world.session(&name).await.files().unwrap();
        for file in entries.iter().flat_map(|item| attached(&item.event)) {
            let found = store.load(file).await.unwrap();
            let bytes = STANDARD.decode(found.as_deref().unwrap()).unwrap();
            prop_assert_eq!(format!("{}.pdf", bytes.last().unwrap() % 16), &*file.name);
            prop_assert_eq!(bytes.len() as u64, file.size);
        }
    }
    Ok(())
}

fn attached(event: &Entry) -> &[FileRef] {
    match event {
        Entry::Words(Message { files, .. }) | Entry::ToolResult { files, .. } => files,
        _ => &[],
    }
}

fn run<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(future)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(192))]

    #[test]
    fn the_folder_holds_what_some_line_names_and_no_withdrawn_file_returns(
        steps in vec((0..4u8, step()), 1..14),
    ) {
        run(live(steps))?;
    }

    /// A process can end at any byte of a line, and any conversation can be
    /// the first one to open after that.
    #[test]
    fn no_file_of_an_interrupted_line_is_lost_in_any_order_of_opening(
        said in vec((0..3usize, 0..FILES), 1..8),
        orphan in 0..FILES,
        cuts in vec((0..3usize, 1..2000usize), 1..3),
        opened in vec(0..3usize, 1..8),
    ) {
        run(async {
            let root = tempfile::tempdir().unwrap();
            let db = Sessions::at(root.path());
            let names = ["a", "b", "c"];
            for name in names {
                drop(create(&db, name).await);
            }
            for (name, file) in said {
                say(&mut resume(&db, names[name]).await, "Keep it.", plan(file)).await;
            }
            // The mark of the interrupted message is still there.
            let session = resume(&db, "a").await;
            drop(session.files().unwrap().put(vec![plan(orphan)]).await.unwrap());
            drop(session);
            let owner = folder(root.path()).parent().unwrap().to_owned();
            for (name, bytes) in cuts {
                let journal = owner.join(format!("s{:02x}.jsonl", names[name].as_bytes()[0]));
                let whole = fs::read(&journal).unwrap();
                // Only the last line can be incomplete.
                let end = whole.len() - 1;
                let last = whole[..end].iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
                if last > 0 && whole.ends_with(b"\n") {
                    fs::write(&journal, &whole[..(end + 1 - bytes.min(end - last)).max(last + 1)]).unwrap();
                }
            }
            for name in opened {
                let named = mentioned(root.path());
                drop(resume(&db, names[name]).await);
                let kept: BTreeSet<_> = kept(root.path()).into_iter().collect();
                prop_assert!(named.is_subset(&kept), "{named:?} {kept:?}");
                prop_assert_eq!(named, mentioned(root.path()));
            }
            // Once each one has recovered, nothing else is left.
            for name in names.iter().chain(&["a"]) {
                drop(resume(&db, name).await);
            }
            let kept: BTreeSet<_> = kept(root.path()).into_iter().collect();
            prop_assert_eq!(kept, mentioned(root.path()));
            Ok(())
        })?;
    }
}

/// Each thread stands for a process of its own. Two write, one leaves files
/// without a message and sweeps them, and one withdraws its own lines.
#[test]
fn files_survive_writers_openings_and_withdrawals_at_the_same_time() {
    const ROUNDS: usize = 40;
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| {
        let db = Sessions::at(root.path());
        run(async { drop(create(&db, name).await) });
        db
    };
    let dbs = ["left", "right", "crash", "forget"].map(|name| (name, at(name)));
    thread::scope(|scope| {
        for (name, db) in &dbs {
            scope.spawn(move || {
                run(async {
                    let mut session = Some(resume(db, name).await);
                    for round in 0..ROUNDS {
                        // Nobody else names this one, so only its own line keeps it.
                        let bytes = format!("%PDF-1.7 {name} {round}");
                        let file = attachment("plan.pdf", bytes.as_bytes());
                        if session.is_none() {
                            session = Some(resume(db, name).await);
                        }
                        let open = session.as_mut().unwrap();
                        match *name {
                            "crash" => {
                                drop(open.files().unwrap().put(vec![file]).await);
                                session = None;
                            }
                            "forget" => {
                                let line = say(open, &format!("Round {round}."), file).await;
                                // It gives up while another one is in the
                                // middle of a line, and a later one catches up.
                                if open.purge_withdrawals(&[line]).await.is_err() {
                                    session = None;
                                }
                            }
                            _ => {
                                say(open, "Keep it.", file).await;
                            }
                        }
                    }
                });
            });
        }
    });
    let mut named = BTreeSet::new();
    for (name, db) in &dbs {
        run(async {
            let session = resume(db, name).await;
            let items = session.items().unwrap();
            let all: Vec<_> = items
                .iter()
                .flat_map(|item| attached(&item.event))
                .collect();
            if ["left", "right"].contains(name) {
                assert_eq!(all.len(), ROUNDS);
            }
            for file in all {
                let found = session.files().unwrap().load(file).await.unwrap();
                let size = found.expect("a file that a line names").len() as u64;
                assert_eq!(size, file.size.div_ceil(3) * 4);
                named.insert(file.sha256.clone());
            }
        });
    }
    let kept: BTreeSet<_> = kept(root.path()).into_iter().collect();
    assert_eq!(kept, named);
}
