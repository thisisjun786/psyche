// SPDX-License-Identifier: AGPL-3.0-only
//! What a declared space that observes sees of the folder of the conversation: names, sizes and
//! times. [`super::documents`] reads what people wrote there.
use psys_kit::exclusions::Exclusions;
use psys_outlets::{At, BoxFuture, run::WorkerError};
use psys_world::space::{Look, Sight, Surroundings};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::UNIX_EPOCH,
};

/// The next look, unless a finished turn brings one earlier.
const EVERY_MS: u64 = 10 * 60 * 1000;
/// A larger folder is not watched. Reading it again and again would cost more than it tells.
const MOST: usize = 20_000;
const NAMED: usize = 20;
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
    fn names(&self, changed: &[&String]) -> String {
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
        text.join("\n")
    }

    fn sight(&self, files: Files) -> Sight {
        let mut digest = Sha256::new();
        for (name, (size, time)) in &files {
            digest.update(name.as_bytes());
            digest.update(size.to_le_bytes());
            digest.update(time.to_le_bytes());
            digest.update([0]);
        }
        let id = base16ct::lower::encode_string(&digest.finalize());
        let mut looked = self.looked.lock().unwrap_or_else(PoisonError::into_inner);
        let text = match looked.recorded.as_ref() {
            // Nobody knows what changed before this process.
            None => format!("{} files", files.len()),
            Some(before) => {
                let changed = files
                    .iter()
                    .filter(|(name, is)| before.get(*name) != Some(is));
                let gone = before.keys().filter(|name| !files.contains_key(*name));
                let changed: Vec<_> = changed.map(|(name, _)| name).chain(gone).collect();
                self.names(&changed)
            }
        };
        looked.last = Some((id.clone(), files));
        Sight {
            id,
            text,
            sources: vec![],
        }
    }
}

/// An error says why nobody knows what is in the folder.
pub(super) fn list(root: &Path) -> Result<Files, String> {
    let mut files = Files::new();
    let mut open = vec![root.to_path_buf()];
    let mut entries = 0;
    while let Some(folder) = open.pop() {
        let read = match std::fs::read_dir(&folder) {
            Ok(read) => read,
            Err(error) if folder == root => {
                return Err(format!("the folder cannot be read: {}", error.kind()));
            }
            // One closed folder does not hide the others.
            Err(_) => continue,
        };
        for entry in read.flatten() {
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
            let Ok(data) = entry.metadata() else { continue };
            let time = data.modified().ok();
            let time = time.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
            let path = entry.path();
            let path = path.strip_prefix(root).unwrap_or(&path);
            let is = (data.len(), time.unwrap_or_default().as_millis());
            files.insert(path.to_string_lossy().into_owned(), is);
        }
    }
    Ok(files)
}

impl Surroundings for Folder {
    fn look(&self, _: At) -> BoxFuture<'_, Result<Look, WorkerError>> {
        Box::pin(async move {
            let root = self.root.clone();
            let files = tokio::task::spawn_blocking(move || list(&root)).await;
            let files = files.unwrap_or_else(|_| Err("the look was cut off".into()));
            Ok(match files {
                Ok(files) => Look::Seen(self.sight(files)),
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
}
