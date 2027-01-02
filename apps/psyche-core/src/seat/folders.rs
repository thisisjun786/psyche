// SPDX-License-Identifier: AGPL-3.0-only
//! The folders that one database serves. Next to the usual one, T3, the steps of a scenario and a
//! folder named with `--sessions` each keep conversations of their own, and one backup holds all.
use super::{binding, connected, selection::MARKER};
use crate::config;
use std::{
    collections::BTreeSet,
    fs::{self, DirBuilder},
    io,
    os::unix::fs::DirBuilderExt as _,
    path::{Path, PathBuf},
};

/// Where the home keeps the place of each folder that nothing else leads to.
const NOTES: &str = "folders";
const T3: &str = "t3";

/// A folder that is bound like the usual one.
pub(crate) struct Beside {
    pub path: PathBuf,
    /// Its place in a restored data folder.
    pub at: PathBuf,
    /// The name and the token of its journal.
    pub journal: (String, String),
}

fn names(folder: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(folder) {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(vec![]);
        }
        entries => entries?,
    };
    let mut names = entries
        .map(|entry| Ok(entry?.file_name().into_string().unwrap_or_default()))
        .collect::<io::Result<Vec<_>>>()?;
    names.retain(|name| !name.is_empty());
    names.sort();
    Ok(names)
}

fn real(path: &Path) -> Option<PathBuf> {
    path.canonicalize().ok()
}

/// The steps of scenarios, in the folder whose conversations made them.
fn steps(path: &Path, at: &Path) -> io::Result<Vec<(PathBuf, PathBuf)>> {
    let mut names = names(path)?;
    names.retain(|name| name.starts_with("scenarios-"));
    let steps = names.into_iter().map(|name| {
        let inner = Path::new(&name).join("steps");
        (path.join(&inner), at.join(inner))
    });
    Ok(steps.collect())
}

/// Every other bound folder of this home.
pub(crate) fn beside(sessions: &Path) -> io::Result<Vec<Beside>> {
    let mut candidates = vec![];
    // A restored data folder brings its own, until this home knows a later place.
    let data = sessions.parent().map(Path::to_owned);
    for home in config::home().into_iter().chain(data) {
        for name in names(&home.join(T3))? {
            let inner = Path::new(T3).join(name);
            candidates.push((home.join(&inner), inner));
        }
        for name in names(&home.join(NOTES))? {
            let inner = Path::new(NOTES).join(&name);
            let note = home.join(&inner);
            // A restore puts the folder itself here.
            let path = match note.is_dir() {
                true => note,
                false => match fs::read_to_string(note) {
                    Ok(path) => path.into(),
                    Err(_) => continue,
                },
            };
            // Another database can have made a new binding there since.
            let same = binding(&path.join(MARKER)).is_ok_and(|b| b.is_some_and(|b| b.id == name));
            if same {
                candidates.push((path, inner));
            }
        }
    }
    let mut all = steps(sessions, Path::new("sessions"))?;
    for (path, at) in candidates {
        let inner = steps(&path, &at)?;
        all.push((path, at));
        all.extend(inner);
    }
    // One folder can have several names.
    let usual = binding(&sessions.join(MARKER)).ok().flatten();
    let mut seen: BTreeSet<_> = usual.into_iter().map(|journal| journal.id).collect();
    let mut found = vec![];
    for (path, at) in all {
        if !connected(&path) || real(&path) == real(sessions) {
            continue;
        }
        let journal = binding(&path.join(MARKER)).map_err(|error| io::Error::other(error.1))?;
        if let Some(journal) = journal
            && seen.insert(journal.id.clone())
        {
            let journal = (journal.id, journal.token);
            found.push(Beside { path, at, journal });
        }
    }
    Ok(found)
}

/// Remember where a folder is that a backup would not find by itself. Without the note a backup
/// says that it lacks the files of this folder, so a failure here stops nothing.
pub(super) fn note(dir: &Path, journal: &str) {
    let Ok(home) = config::home() else {
        return;
    };
    let Some(path) = real(dir) else {
        return;
    };
    let usual = real(&home.join("sessions")).is_some_and(|usual| path == usual);
    let t3 = real(&home.join(T3)).is_some_and(|t3| path.starts_with(t3));
    // Its scenarios lead to it.
    let step = path.file_name().is_some_and(|name| name == "steps")
        && (path.parent().and_then(Path::file_name))
            .is_some_and(|name| name.to_string_lossy().starts_with("scenarios-"));
    let (Some(text), false) = (path.to_str(), usual || t3 || step) else {
        return;
    };
    let notes = home.join(NOTES);
    let note = notes.join(journal);
    if real(&note).is_some_and(|known| known == path) {
        return;
    }
    if fs::read_to_string(&note).is_ok_and(|known| known == text) {
        return;
    }
    let mut made = DirBuilder::new();
    let _ = made
        .recursive(true)
        .mode(0o700)
        .create(&notes)
        .and_then(|()| {
            // Another program reads the whole note or none.
            let draft = notes.join(format!(".{journal}-{}", std::process::id()));
            fs::write(&draft, text)?;
            fs::rename(draft, note)
        });
}
