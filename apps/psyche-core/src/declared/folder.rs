// SPDX-License-Identifier: AGPL-3.0-only
//! What a declared space that observes sees of the folder of the conversation: names, sizes and
//! times. [`super::documents`] reads what people wrote there.
use psys_kit::exclusions::Exclusions;
use psys_outlets::{At, BoxFuture, run::WorkerError};
use psys_world::space::{Look, Sight, Surroundings};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::UNIX_EPOCH,
};

/// The next look, unless a finished turn brings one earlier.
const EVERY_MS: u64 = 10 * 60 * 1000;
/// A larger folder is not watched. Reading it again and again would cost more than it tells.
const MOST: usize = 20_000;
const NAMED: usize = 20;
/// The watched folder itself among those that could not be read in full.
const HERE: &str = ".";
/// Folders that tools fill by themselves, in any case.
const MADE: [&str; 9] = [
    "target",
    "node_modules",
    "dist",
    "build",
    "_build",
    "coverage",
    "htmlcov",
    "__pycache__",
    "venv",
];

/// Size and time of each file, by its path in the folder.
pub(super) type Files = BTreeMap<String, (u64, u128)>;

#[derive(Default)]
pub(super) struct Listing {
    pub files: Files,
    /// The folders that could not be read, or not all of them. Nobody knows what is in there.
    pub closed: BTreeSet<String>,
}

impl Listing {
    /// Whether a file of this name may be there although it is not in the list.
    pub fn hides(&self, name: &str) -> bool {
        let inside = |folder: &String| {
            let rest = name.strip_prefix(folder.as_str());
            folder == HERE || rest.is_some_and(|rest| rest.starts_with('/'))
        };
        self.closed.iter().any(inside)
    }
}

pub(crate) struct Folder {
    root: PathBuf,
    exclusions: Exclusions,
    looked: Mutex<Looked>,
}

#[derive(Default)]
struct Looked {
    /// The files of the last state on record, if this process saw them.
    recorded: Option<Files>,
    /// The last look and its name. It may never have been written down.
    last: Option<(String, Files)>,
}

impl Folder {
    pub fn new(root: &Path, exclusions: Exclusions) -> Self {
        Self {
            root: root.into(),
            exclusions,
            looked: Mutex::default(),
        }
    }

    /// The names that may be written down, and how many others there are.
    fn names(&self, changed: &[&String], between: &str) -> String {
        let may = |name: &&&String| {
            let name = name.as_str();
            self.exclusions.receipt(name.into()).as_deref() == Some(name)
        };
        let named: Vec<_> = changed.iter().filter(may).take(NAMED).collect();
        let more = changed.len() - named.len();
        let mut text: Vec<_> = named.into_iter().map(|name| (**name).clone()).collect();
        if more > 0 {
            text.push(format!("and {more} more"));
        }
        text.join(between)
    }

    fn sight(&self, mut listing: Listing) -> Look {
        let mut looked = self.looked.lock().unwrap_or_else(PoisonError::into_inner);
        // What lies in a closed folder is neither gone nor the same. It stays as it was last seen.
        for (name, is) in looked.recorded.iter().flatten() {
            if !listing.files.contains_key(name) && listing.hides(name) {
                listing.files.insert(name.clone(), *is);
            }
        }
        let Listing { files, closed } = listing;
        let mut digest = Sha256::new();
        for (name, (size, time)) in &files {
            digest.update(name.as_bytes());
            digest.update(size.to_le_bytes());
            digest.update(time.to_le_bytes());
            digest.update([0]);
        }
        let id = base16ct::lower::encode_string(&digest.finalize());
        let text = match looked.recorded.as_ref() {
            // Nobody knows what changed before this process.
            None => format!("{} files", files.len()),
            Some(before) => {
                let changed = files
                    .iter()
                    .filter(|(name, is)| before.get(*name) != Some(is));
                let gone = before.keys().filter(|name| !files.contains_key(*name));
                let changed: Vec<_> = changed.map(|(name, _)| name).chain(gone).collect();
                self.names(&changed, "\n")
            }
        };
        looked.last = Some((id.clone(), files));
        let sight = Sight {
            id,
            text,
            sources: vec![],
        };
        if closed.is_empty() {
            return Look::Seen(sight);
        }
        let closed = self.names(&closed.iter().collect::<Vec<_>>(), ", ");
        Look::Partly(sight, format!("folders that cannot be read: {closed}"))
    }
}

/// An error says why nobody knows what is in the folder.
pub(super) fn list(root: &Path) -> Result<Listing, String> {
    let mut all = Listing::default();
    let name_of = |path: &Path| match path.strip_prefix(root).unwrap_or(path).to_string_lossy() {
        here if here.is_empty() => HERE.into(),
        inside => inside.into_owned(),
    };
    let mut open = vec![root.to_path_buf()];
    let mut entries = 0;
    while let Some(folder) = open.pop() {
        let read = match std::fs::read_dir(&folder) {
            Ok(read) => read,
            Err(error) if folder == root => {
                return Err(format!("the folder cannot be read: {}", error.kind()));
            }
            // It went away since its parent was read.
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            // One closed folder does not hide the others.
            Err(_) => {
                all.closed.insert(name_of(&folder));
                continue;
            }
        };
        for entry in read {
            let Ok(entry) = entry else {
                all.closed.insert(name_of(&folder));
                continue;
            };
            entries += 1;
            if entries > MOST {
                return Err(format!("the folder holds more than {MOST} entries"));
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if name.starts_with('.') || kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                if !MADE.contains(&&*name.to_lowercase()) {
                    open.push(entry.path());
                }
                continue;
            }
            let data = match entry.metadata() {
                Ok(data) => data,
                Err(error) => {
                    if error.kind() != ErrorKind::NotFound {
                        all.closed.insert(name_of(&folder));
                    }
                    continue;
                }
            };
            let time = data.modified().ok();
            let time = time.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
            let is = (data.len(), time.unwrap_or_default().as_millis());
            all.files.insert(name_of(&entry.path()), is);
        }
    }
    Ok(all)
}

impl Surroundings for Folder {
    fn look(&self, _: At) -> BoxFuture<'_, Result<Look, WorkerError>> {
        Box::pin(async move {
            let root = self.root.clone();
            let files = tokio::task::spawn_blocking(move || list(&root)).await;
            let files = files.unwrap_or_else(|_| Err("the look was cut off".into()));
            Ok(match files {
                Ok(listing) => self.sight(listing),
                Err(why) => Look::Unknown(why),
            })
        })
    }

    fn recorded(&self, sight: &str) {
        let mut looked = self.looked.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, files)) = looked.last.take_if(|(id, _)| id == sight) {
            looked.recorded = Some(files);
        }
    }

    fn expected(&self, now: At) -> Option<At> {
        Some(At(now.0.saturating_add(EVERY_MS)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn seen(folder: &Folder, at: u64) -> Sight {
        match folder.look(At(at)).await.unwrap() {
            Look::Seen(sight) => sight,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_folder_shows_which_files_changed_and_nothing_that_they_hold() {
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let owner = crate::index::owner();
        let exclusions = Exclusions::open_with_log(home.path(), &owner, None).unwrap();
        let folder = Folder::new(root.path(), exclusions);
        let write = |name: &str, text: &str| {
            let path = root.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("plan.md", "the launch is in May");
        let first = seen(&folder, 1).await;
        assert_eq!(first.text, "1 files");
        folder.recorded(&first.id);
        // What tools make and what is hidden does not count as a change.
        for made in [
            "target/debug/app",
            "web/dist/report.html",
            "Build/a.txt",
            "coverage/index.html",
        ] {
            write(made, "x");
        }
        write(".git/index", "x");
        let same = seen(&folder, 2).await;
        assert_eq!(same.id, first.id);
        write("notes/today.md", "call the harbor");
        let next = seen(&folder, 3).await;
        assert_ne!(next.id, first.id);
        assert_eq!(next.text, "notes/today.md");
        // It was not written down, so the next look still tells it, with what came since.
        assert_eq!(seen(&folder, 3).await, next);
        write("notes/later.md", "buy rope");
        let more = seen(&folder, 3).await;
        assert_eq!(more.text, "notes/later.md\nnotes/today.md");
        folder.recorded(&more.id);
        std::fs::remove_file(root.path().join("plan.md")).unwrap();
        assert_eq!(seen(&folder, 4).await.text, "plan.md");
        // The next look is planned, so an idle conversation notices too.
        assert!(folder.expected(At(4)).unwrap() > At(4));
        let gone = Folder::new(&root.path().join("none"), folder.exclusions.clone());
        let Look::Unknown(why) = gone.look(At(5)).await.unwrap() else {
            panic!("saw a folder that is not there")
        };
        assert_eq!(why, "the folder cannot be read: entity not found");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_closed_subfolder_is_unknown_and_neither_gone_nor_unchanged() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let owner = crate::index::owner();
        let exclusions = Exclusions::open_with_log(home.path(), &owner, None).unwrap();
        let folder = Folder::new(root.path(), exclusions);
        let notes = root.path().join("notes");
        std::fs::create_dir(&notes).unwrap();
        std::fs::write(notes.join("today.md"), "call the harbor").unwrap();
        std::fs::write(root.path().join("plan.md"), "the launch is in May").unwrap();
        let may = |mode| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&notes, mode).unwrap();
        };
        let first = seen(&folder, 1).await;
        folder.recorded(&first.id);
        // Closed as a whole, and a list of names without what the files are.
        for mode in [0o000, 0o400] {
            may(mode);
            if std::fs::metadata(notes.join("today.md")).is_ok() {
                // Nothing is closed for the superuser.
                return;
            }
            let Look::Partly(sight, why) = folder.look(At(2)).await.unwrap() else {
                may(0o700);
                panic!("took a closed folder for a good look")
            };
            assert_eq!(why, "folders that cannot be read: notes");
            assert_eq!(sight.id, first.id);
        }
        // The rest of the folder is still followed.
        std::fs::write(root.path().join("list.md"), "rope").unwrap();
        let Look::Partly(sight, _) = folder.look(At(3)).await.unwrap() else {
            panic!("took a closed folder for a good look")
        };
        assert_eq!(sight.text, "list.md");
        folder.recorded(&sight.id);
        may(0o700);
        assert_eq!(seen(&folder, 4).await.id, sight.id);
    }
}
