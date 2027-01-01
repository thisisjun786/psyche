// SPDX-License-Identifier: AGPL-3.0-only
//! Paths that stay out of reach while the tools work in a folder around them,
//! such as a home folder that also holds the worker and the session journals.
use std::collections::{BTreeSet, VecDeque};
use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};

const FILE: &str = "--keep-file";
const FOLDER: &str = "--keep-folder";
const FROZEN: &str = "--freeze-folder";
const FREE: &str = "--free-folder";

/// What a worker must protect. The host resolves it before the launch, and the
/// worker enforces it for file tools and for the shell it starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    /// Files and links that nothing may change, replace or remove.
    files: BTreeSet<PathBuf>,
    /// Folders that nothing may read or change.
    folders: BTreeSet<PathBuf>,
    /// Folders that a shell may read and not change, such as the original of a
    /// copy that it works in.
    frozen: BTreeSet<PathBuf>,
    /// The one folder that stays open to changes, also within a frozen one.
    free: Option<PathBuf>,
}

impl Kept {
    /// Protect `files` from changes and `folders` from any access. Full file
    /// access can reach outside the working folder. Reserve missing names too.
    ///
    /// # Errors
    ///
    /// Fails if a path cannot be resolved.
    pub fn around(root: &Path, files: &[PathBuf], folders: &[PathBuf]) -> io::Result<Self> {
        real(root)?;
        let mut kept = Self::default();
        for file in files {
            let end = kept.trail(file)?;
            kept.files.insert(end);
        }
        for folder in folders {
            let end = kept.trail(folder)?;
            kept.folders.insert(end);
        }
        // Covering a parent already hides its children. Mounting a child
        // after the parent was covered would fail in the shell.
        let all = kept.folders.clone();
        kept.folders
            .retain(|path| !path.ancestors().skip(1).any(|p| all.contains(p)));
        kept.files
            .retain(|path| !path.ancestors().any(|p| all.contains(p)));
        Ok(kept)
    }

    /// Also keep a shell from changing `folders`, except for what lies beneath
    /// `free`. The call fails where the system cannot hold it. File tools with
    /// session access reach neither.
    ///
    /// # Errors
    ///
    /// Fails if a path cannot be resolved.
    pub fn freezing(mut self, folders: &[PathBuf], free: &Path) -> io::Result<Self> {
        for folder in folders {
            self.frozen.insert(real(&folder.canonicalize()?)?);
        }
        // One within another says nothing new, and its siblings are not free.
        let all = self.frozen.clone();
        (self.frozen).retain(|path| !path.ancestors().skip(1).any(|above| all.contains(above)));
        self.free = Some(real(&free.canonicalize()?)?);
        Ok(self)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.folders.is_empty() && self.frozen.is_empty()
    }

    #[doc(hidden)]
    pub fn frozen(&self) -> impl Iterator<Item = &Path> {
        self.frozen.iter().map(PathBuf::as_path)
    }

    #[doc(hidden)]
    pub fn free(&self) -> Option<&Path> {
        self.free.as_deref()
    }

    #[doc(hidden)]
    pub fn files(&self) -> impl Iterator<Item = &Path> {
        self.files.iter().map(PathBuf::as_path)
    }

    #[doc(hidden)]
    pub fn folders(&self) -> impl Iterator<Item = &Path> {
        self.folders.iter().map(PathBuf::as_path)
    }

    fn paths(&self) -> impl Iterator<Item = &Path> {
        self.files().chain(self.folders()).chain(self.frozen())
    }

    /// Every folder above a kept path, outermost first. Moving one away would
    /// let another file take the place of the kept one.
    #[doc(hidden)]
    pub fn above(&self) -> BTreeSet<&Path> {
        self.paths()
            .flat_map(|path| path.ancestors().skip(1))
            .filter(|path| path.parent().is_some())
            .collect()
    }

    /// Follow `path` one link at a time and keep each link on the way, because
    /// replacing any of them changes where the path leads.
    fn trail(&mut self, path: &Path) -> io::Result<PathBuf> {
        let path = std::path::absolute(path)?;
        let mut left: VecDeque<_> = parts(&path);
        let mut at = PathBuf::from("/");
        let mut links = 0;
        let mut missing = 0_usize;
        while let Some(part) = left.pop_front() {
            if part == ".." {
                at.pop();
                missing = missing.saturating_sub(1);
                continue;
            }
            if missing != 0 {
                at.push(part);
                missing += 1;
                continue;
            }
            let next = at.join(&part);
            match next.symlink_metadata() {
                Ok(info) if info.is_symlink() => {}
                Ok(_) => {
                    at = next;
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    // Resolve the existing parent with its on-disk spelling.
                    // No component below a missing name can be a link yet.
                    at = at.canonicalize()?.join(part);
                    missing = 1;
                    continue;
                }
                Err(e) => return Err(e),
            }
            links += 1;
            if links > 40 {
                return Err(io::Error::other("too many symbolic links"));
            }
            let target = next.read_link()?;
            self.files.insert(real(&next)?);
            if target.is_absolute() {
                at = PathBuf::from("/");
            }
            for part in parts(&target).into_iter().rev() {
                left.push_front(part);
            }
        }
        if missing == 0 { real(&at) } else { Ok(at) }
    }

    // Keep ordinary project shells usable by programs that launch their own
    // sandbox. Only wrap a shell where the working tree overlaps kept paths.
    #[doc(hidden)]
    pub fn shell_args(&self, root: &Path) -> io::Result<Vec<OsString>> {
        let root = root.canonicalize()?;
        if self.free.is_some()
            || self
                .paths()
                .any(|path| path.starts_with(&root) || root.starts_with(path))
        {
            return Ok(self.args());
        }
        Ok(Vec::new())
    }

    #[doc(hidden)]
    #[must_use]
    pub fn args(&self) -> Vec<OsString> {
        let flagged = |flag: &'static str, path: &Path| [flag.into(), path.into()];
        self.files()
            .flat_map(|path| flagged(FILE, path))
            .chain(self.folders().flat_map(|path| flagged(FOLDER, path)))
            .chain(self.frozen().flat_map(|path| flagged(FROZEN, path)))
            .chain(self.free().into_iter().flat_map(|path| flagged(FREE, path)))
            .collect()
    }

    /// Read back [`Self::args`]. Other arguments are left alone.
    #[doc(hidden)]
    pub fn from_args(mut args: impl Iterator<Item = OsString>) -> Self {
        let mut kept = Self::default();
        while let Some(arg) = args.next() {
            let paths = if arg == FILE {
                &mut kept.files
            } else if arg == FOLDER {
                &mut kept.folders
            } else if arg == FROZEN {
                &mut kept.frozen
            } else if arg == FREE {
                kept.free = args.next().map(PathBuf::from);
                continue;
            } else {
                continue;
            };
            paths.extend(args.next().map(PathBuf::from));
        }
        kept
    }
}

fn parts(path: &Path) -> VecDeque<OsString> {
    path.components()
        .filter(|part| matches!(part, Component::Normal(_) | Component::ParentDir))
        .map(|part| part.as_os_str().to_owned())
        .collect()
}

/// The place as the system names it, without following a link at the end.
#[cfg(not(target_os = "macos"))]
fn real(path: &Path) -> io::Result<PathBuf> {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return path.canonicalize();
    };
    Ok(folder.canonicalize()?.join(name))
}

/// The sandbox compares names exactly, while the volume usually ignores case
/// and shows the same folder beneath `/System/Volumes/Data` too.
#[cfg(target_os = "macos")]
fn real(path: &Path) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return path.canonicalize();
    };
    let folder = location(&std::fs::File::open(folder)?)?;
    let info = folder.join(name).symlink_metadata()?;
    // A file with several names must keep the one that was given.
    let mut found = None;
    let Ok(entries) = std::fs::read_dir(&folder) else {
        return Ok(folder.join(name));
    };
    for entry in entries {
        let entry = entry?;
        let same = entry.file_name();
        if same == name {
            return Ok(folder.join(name));
        }
        let alike = same.as_bytes().eq_ignore_ascii_case(name.as_bytes());
        if found.is_none() || alike {
            let other = entry.path().symlink_metadata();
            if other.is_ok_and(|other| (other.dev(), other.ino()) == (info.dev(), info.ino())) {
                found = Some(same);
            }
        }
    }
    found
        .map(|name| folder.join(name))
        .ok_or_else(|| io::ErrorKind::NotFound.into())
}

/// Where an open file or folder is now.
#[doc(hidden)]
pub fn location(file: &std::fs::File) -> io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStringExt;
        let mut name = vec![0_u8; libc::PATH_MAX as usize];
        // SAFETY: F_GETPATH writes at most PATH_MAX bytes with a terminator.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, name.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        name.truncate(name.iter().position(|b| *b == 0).unwrap_or(0));
        Ok(OsString::from_vec(name).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_folder_around_them_keeps_the_files_their_links_and_the_folders() {
        let temp = std::env::temp_dir().join(format!("kept-{}", std::process::id()));
        fs::create_dir_all(temp.join("home/bin")).unwrap();
        fs::create_dir_all(temp.join("home/state/sessions")).unwrap();
        fs::create_dir_all(temp.join("opt")).unwrap();
        fs::write(temp.join("opt/worker"), "").unwrap();
        symlink("../../opt/worker", temp.join("home/bin/worker")).unwrap();
        symlink("state", temp.join("home/linked")).unwrap();
        let root = real(&temp).unwrap();
        let files = [temp.join("home/bin/worker")];
        let folders = [
            temp.join("home/missing/../linked/sessions"),
            temp.join("home/absent"),
        ];
        let kept = Kept::around(&temp.join("home"), &files, &folders).unwrap();
        for file in ["opt/worker", "home/bin/worker", "home/linked"] {
            assert!(kept.files.contains(&root.join(file)), "{file}: {kept:?}");
        }
        assert!(
            kept.folders()
                .eq([root.join("home/absent"), root.join("home/state/sessions")])
        );
        assert!(kept.above().contains(root.join("home/bin").as_path()));
        assert_eq!(Kept::from_args(kept.args().into_iter()), kept);
        let held = (kept.clone())
            .freezing(&[temp.join("home")], &temp.join("home/state"))
            .unwrap();
        assert!(held.frozen().eq([root.join("home")]));
        assert_eq!(held.free(), Some(root.join("home/state").as_path()));
        assert_eq!(Kept::from_args(held.args().into_iter()), held);
        // A project beside the records can still name them by absolute path.
        fs::create_dir(temp.join("home/project")).unwrap();
        let apart = Kept::around(&temp.join("home/project"), &files, &folders).unwrap();
        assert_eq!(apart, kept);
        assert!(
            apart
                .shell_args(&temp.join("home/project"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(kept.shell_args(&temp.join("home")).unwrap(), kept.args());
        #[cfg(target_os = "macos")]
        {
            let data = Path::new("/System/Volumes/Data").join(root.strip_prefix("/").unwrap());
            assert_eq!(Kept::around(&data, &files, &folders).unwrap(), kept);
            let folders = [temp.join("home/STATE/Sessions")];
            if folders[0].exists() {
                let kept = Kept::around(&temp, &files, &folders).unwrap();
                assert!(kept.folders().eq([root.join("home/state/sessions")]));
            }
        }
        fs::remove_dir_all(temp).unwrap();
    }
}
