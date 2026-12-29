// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! An unpacked archive: the programs, their PostgreSQL and a product's parts.
//!
//! The list in [`LIST`] names every file with its checksum, so the checksum of
//! the list alone stands for the whole folder. `scripts/release/archive.py`
//! writes it, for Psyche and for a product that adds its parts.
use crate::update::{at, hash, reached, sync, verified_copy};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs::{self, File, Permissions},
    os::unix::fs::{DirBuilderExt, PermissionsExt, symlink},
    path::{Component, Path, PathBuf},
};

pub(crate) const LIST: &str = "psyche-archive.json";
const PROGRAM: &str = "psyche";
/// Left by the macOS file browser. Never part of an archive.
const IGNORED: &str = ".DS_Store";

#[derive(Deserialize)]
struct List {
    format: u32,
    files: BTreeMap<PathBuf, Entry>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(untagged)]
enum Entry {
    File {
        sha256: String,
        #[serde(default)]
        executable: bool,
    },
    /// A name for a file in the same folder, as shared libraries have.
    Link { link: PathBuf },
}

/// What an update replaces: the unpacked folder around this program, or the
/// program alone when it was installed without one.
pub(crate) fn unit(program: &Path) -> PathBuf {
    program
        .canonicalize()
        .ok()
        .and_then(|path| Some(path.parent()?.to_owned()))
        .filter(|folder| folder.join(LIST).is_file())
        .unwrap_or_else(|| program.to_owned())
}

/// The program to run in an installed or saved unit.
pub(crate) fn program(unit: &Path) -> PathBuf {
    if unit.is_dir() {
        unit.join(PROGRAM)
    } else {
        unit.to_owned()
    }
}

fn read(folder: &Path) -> Result<(String, List), String> {
    let path = folder.join(LIST);
    let bytes = fs::read(&path).map_err(at(&path))?;
    let sum = hash(&bytes[..], std::io::sink()).map_err(at(&path))?;
    let list: List = serde_json::from_slice(&bytes).map_err(at(&path))?;
    if list.format != 1 {
        return Err(at(&path)("this version cannot read the archive's format"));
    }
    let plain = |path: &Path| {
        path.components()
            .all(|part| matches!(part, Component::Normal(_)))
            && path.file_name().is_some()
    };
    for (name, entry) in &list.files {
        let link = match entry {
            Entry::Link { link } => link.components().count() == 1 && plain(link),
            Entry::File { .. } => true,
        };
        if !plain(name) || name == Path::new(LIST) || !link {
            return Err(at(&path)(format!("unsafe name {}", name.display())));
        }
    }
    if !matches!(
        list.files.get(Path::new(PROGRAM)),
        Some(Entry::File {
            executable: true,
            ..
        })
    ) {
        return Err(at(&path)("lists no psyche program"));
    }
    Ok((sum, list))
}

/// The checksum of the list, once the folder holds exactly what it names.
pub(crate) fn digest(folder: &Path) -> Result<String, String> {
    let (sum, mut list) = read(folder)?;
    compare(folder, Path::new(""), &mut list.files)?;
    match list.files.keys().next() {
        Some(missing) => Err(at(&folder.join(missing))("missing from the archive folder")),
        None => Ok(sum),
    }
}

/// Take every entry found on disk out of `listed`.
fn compare(
    folder: &Path,
    inside: &Path,
    listed: &mut BTreeMap<PathBuf, Entry>,
) -> Result<(), String> {
    let place = folder.join(inside);
    for entry in place.read_dir().map_err(at(&place))? {
        let entry = entry.map_err(at(&place))?;
        let (path, name) = (entry.path(), inside.join(entry.file_name()));
        let kind = entry.file_type().map_err(at(&path))?;
        if name == Path::new(LIST) || (kind.is_file() && entry.file_name() == IGNORED) {
            continue;
        }
        if kind.is_dir() {
            compare(folder, &name, listed)?;
            continue;
        }
        let found = if kind.is_symlink() {
            Entry::Link {
                link: fs::read_link(&path).map_err(at(&path))?,
            }
        } else if kind.is_file() {
            let mode = entry.metadata().map_err(at(&path))?.permissions().mode();
            let file = File::open(&path).map_err(at(&path))?;
            Entry::File {
                sha256: hash(file, std::io::sink()).map_err(at(&path))?,
                executable: mode & 0o111 != 0,
            }
        } else {
            return Err(at(&path)("not a regular file"));
        };
        match listed.remove(&name) {
            Some(expected) if expected == found => {}
            Some(_) => return Err(at(&path)("does not match the archive")),
            None => return Err(at(&path)("is not part of the archive; move it elsewhere")),
        }
    }
    Ok(())
}

/// Copy exactly the listed files and make them durable. The checksums cover
/// the bytes written here, so later changes to the candidate cannot reach the
/// installation.
pub(crate) fn copy(candidate: &Path, to: &Path, sha256: &str) -> Result<(), String> {
    let (sum, list) = read(candidate)?;
    if sum != sha256 {
        return Err(at(candidate)("does not match the expected SHA-256"));
    }
    let create = |folder: &Path| {
        fs::DirBuilder::new()
            .mode(0o755)
            .create(folder)
            .map_err(at(folder))
    };
    create(to)?;
    reached();
    let mut folders = vec![to.to_owned()];
    for (name, entry) in &list.files {
        let path = to.join(name);
        let parent = path.parent().unwrap_or(to);
        // Entries are sorted, but a sibling can sort between a folder's files.
        for folder in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
            if folder.starts_with(to) && !folder.exists() {
                create(folder)?;
                folders.push(folder.to_owned());
            }
        }
        match entry {
            Entry::Link { link } => symlink(link, &path).map_err(at(&path))?,
            Entry::File { sha256, executable } => {
                let mode = if *executable { 0o755 } else { 0o644 };
                verified_copy(&candidate.join(name), &path, sha256, mode)?;
            }
        }
    }
    // The list itself goes last. Without it the folder is no archive.
    let path = to.join(LIST);
    verified_copy(&candidate.join(LIST), &path, sha256, 0o644)?;
    // An unusual umask must not lock out other users of the installation.
    for folder in folders.iter().rev() {
        fs::set_permissions(folder, Permissions::from_mode(0o755)).map_err(at(folder))?;
        File::open(folder)
            .and_then(|folder| folder.sync_all())
            .map_err(at(folder))?;
    }
    sync(to)
}

/// Exchange two folders in one step, so there is never a moment without one.
pub(crate) fn exchange(new: &Path, installed: &Path) -> Result<(), String> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, new, CWD, installed, RenameFlags::EXCHANGE)
        .map_err(|error| at(installed)(format!("cannot exchange the folder: {error}")))?;
    reached();
    Ok(())
}
