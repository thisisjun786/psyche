// SPDX-License-Identifier: AGPL-3.0-only
//! Files that Git only points to. A commit holds three lines that name the
//! bytes, and the bytes themselves stay outside the history. Psyche writes its
//! own form and also reads the one of Git LFS.
use super::{Error, output};
use crate::large_files::Sha256;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A pointer is never longer than this.
pub(crate) const LONGEST: u64 = 1024;

/// The first line of Psyche's own form.
const OWN: &str = "large-file 1";
const LFS: &str = "version https://git-lfs.github.com/spec/v1";

/// Who wrote a pointer, and so where its bytes are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Form {
    /// In the large-file store.
    Own,
    /// Where Git LFS keeps them.
    Lfs,
}

/// What a pointer says about the bytes it stands for.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Pointer {
    pub form: Form,
    pub sha256: String,
    pub size: u64,
}

impl Pointer {
    /// `None` also for a pointer whose bytes were changed by an extension.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() as u64 > LONGEST {
            return None;
        }
        let text = std::str::from_utf8(bytes).ok()?;
        let mut lines = text.lines();
        let (form, oid) = match lines.next()? {
            OWN => (Form::Own, "sha256 "),
            LFS => (Form::Lfs, "oid sha256:"),
            _ => return None,
        };
        let sha256 = lines.next()?.strip_prefix(oid)?;
        let size = lines.next()?.strip_prefix("size ")?.parse().ok()?;
        let hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
        let pointer = (sha256.len() == 64 && sha256.bytes().all(hex)).then(|| Self {
            form,
            sha256: sha256.into(),
            size,
        })?;
        // A text that only starts like our own form, such as its description,
        // is an ordinary file.
        (form == Form::Lfs || pointer.text() == text).then_some(pointer)
    }

    /// As [`Self::parse`], for a pointer that Git puts into a folder. It ends the
    /// lines there as the person or the repository asked for.
    pub fn checked_out(bytes: &[u8]) -> Option<Self> {
        let plain = std::str::from_utf8(bytes).ok()?.replace("\r\n", "\n");
        Self::parse(plain.as_bytes())
    }

    pub fn own(sha256: &Sha256, size: u64) -> Self {
        Self {
            form: Form::Own,
            sha256: sha256.to_string(),
            size,
        }
    }

    /// The three lines that Git commits in our own form.
    pub fn text(&self) -> String {
        format!("{OWN}\nsha256 {}\nsize {}\n", self.sha256, self.size)
    }

    /// The object of the large-file store behind a pointer of our own.
    pub fn stored(&self) -> Option<(Sha256, u64)> {
        let sha256 = self.sha256.parse().ok()?;
        (self.form == Form::Own).then_some((sha256, self.size))
    }

    /// The hash of the bytes, in either form.
    pub fn named(&self) -> Result<Sha256, Error> {
        self.sha256.parse().map_err(|_| super::invalid())
    }

    /// Where Git LFS looks for the bytes, such as to send them with a push.
    /// `objects` is its folder, `.git/lfs/objects` unless someone moved it.
    pub fn object(&self, objects: &Path) -> PathBuf {
        let (first, second) = (&self.sha256[..2], &self.sha256[2..4]);
        objects.join(first).join(second).join(&self.sha256)
    }
}

/// Every pointer in the index that `git` asks about, with its name.
pub(super) fn find(git: impl Fn(&[&str]) -> Command) -> Result<Vec<(String, Pointer)>, Error> {
    let list = ["ls-files", "-s", "-z", "--", ":(top,attr:filter=lfs)"];
    let list = String::from_utf8(output(git(&list), b"")?).map_err(|_| super::invalid())?;
    // `<mode> <id> <stage>\t<path>`
    let (ids, names): (Vec<_>, Vec<_>) = list
        .split('\0')
        .filter_map(|entry| entry.split_once('\t'))
        .filter_map(|(about, name)| Some((about.split(' ').nth(1)?, name.to_owned())))
        .unzip();
    let found = names.into_iter().zip(read(git, &ids)?);
    Ok(found
        .filter_map(|(name, pointer)| Some((name, pointer?)))
        .collect())
}

/// Every pointer in the objects that `git` lists for these arguments.
pub(super) fn among(
    git: impl Fn(&[&str]) -> Command,
    lists: &[&[&str]],
) -> Result<BTreeSet<Pointer>, Error> {
    let mut ids = BTreeSet::new();
    for list in lists {
        let list = String::from_utf8(output(git(list), b"")?).map_err(|_| super::invalid())?;
        ids.extend(list.lines().map(ToOwned::to_owned));
    }
    let ids: Vec<_> = ids.iter().map(String::as_str).collect();
    Ok(read(git, &ids)?.into_iter().flatten().collect())
}

/// What each of these objects points to, in order.
fn read(git: impl Fn(&[&str]) -> Command, ids: &[&str]) -> Result<Vec<Option<Pointer>>, Error> {
    let ask = |args: &[&str], ids: &[&str]| {
        let lines: String = ids.iter().map(|id| format!("{id}\n")).collect();
        output(git(args), lines.as_bytes())
    };
    let about = "--batch-check=%(objecttype) %(objectsize)";
    let about = ask(&["cat-file", about], ids)?;
    let about = String::from_utf8_lossy(&about).into_owned();
    let mut found = vec![None; ids.len()];
    // An object that is missing here, such as in a partial clone, has no size.
    let short: Vec<(usize, usize)> = about
        .lines()
        .enumerate()
        .filter_map(|(n, line)| Some((n, line.strip_prefix("blob ")?.parse().ok()?)))
        .filter(|(_, size)| *size as u64 <= LONGEST)
        .collect();
    let wanted: Vec<_> = short.iter().map(|(n, _)| ids[*n]).collect();
    let text = ask(&["cat-file", "--batch=%(objectsize)"], &wanted)?;
    let mut rest = text.as_slice();
    for (n, size) in short {
        // `<size>\n<content>\n`
        let start = size.to_string().len() + 1;
        let content = rest.get(start..start + size).ok_or_else(super::invalid)?;
        found[n] = Pointer::parse(content);
        rest = rest.get(start + size + 1..).ok_or_else(super::invalid)?;
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::{command, git};

    #[test]
    fn a_pointer_has_exactly_three_lines_and_nothing_else_passes_for_one() {
        let pointer = Pointer::own(&crate::recovery::digest(b"film"), 4);
        let text = pointer.text();
        assert_eq!(
            text,
            format!("large-file 1\nsha256 {}\nsize 4\n", pointer.sha256)
        );
        let windows = text.replace('\n', "\r\n");
        assert_eq!(Pointer::parse(windows.as_bytes()), None);
        let found = Pointer::checked_out(windows.as_bytes());
        assert_eq!(found.as_ref(), Some(&pointer));
        assert_eq!(Pointer::parse(text.as_bytes()), Some(pointer));
        for other in [
            format!("{text}\n"),
            format!("{text}more\n"),
            text.trim_end().to_owned(),
            text.replace("size 4", "size 04"),
            text.replace("large-file 1", "large-file 2"),
            text.replace('\n', "\r\n"),
            text.to_uppercase(),
        ] {
            assert_eq!(Pointer::parse(other.as_bytes()), None, "{other:?}");
        }
    }

    #[test]
    fn more_pointers_than_a_pipe_holds_are_all_found() {
        let dir = tempfile::tempdir().unwrap();
        let text = |n: usize| {
            format!("version https://git-lfs.github.com/spec/v1\noid sha256:{n:064x}\nsize {n}\n")
        };
        let count = 3000;
        for n in 0..count {
            std::fs::write(dir.path().join(format!("{n:04}.bin")), text(n)).unwrap();
        }
        std::fs::write(dir.path().join(".gitattributes"), "*.bin filter=lfs\n").unwrap();
        git(dir.path(), &["init", "--quiet"], b"").unwrap();
        git(dir.path(), &["-c", "core.fsync=none", "add", "--all"], b"").unwrap();
        let found = find(|args| {
            let mut git = command(dir.path());
            git.args(args);
            git
        })
        .unwrap();
        assert_eq!(found.len(), count);
        for (n, (name, pointer)) in found.into_iter().enumerate() {
            assert_eq!(name, format!("{n:04}.bin"));
            assert_eq!(Some(pointer), Pointer::parse(text(n).as_bytes()));
        }
    }
}
