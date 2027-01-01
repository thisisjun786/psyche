// SPDX-License-Identifier: AGPL-3.0-only
//! Files that Git only points to. Git LFS commits a few lines that name the
//! bytes, and keeps the bytes themselves outside the history.
use super::{Error, output};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A pointer is never longer than this.
pub(crate) const LONGEST: u64 = 1024;

/// What a pointer says about the bytes it stands for.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Pointer {
    pub sha256: String,
    pub size: u64,
}

impl Pointer {
    /// `None` also for a pointer whose bytes were changed by an extension.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() as u64 > LONGEST {
            return None;
        }
        let mut lines = std::str::from_utf8(bytes).ok()?.lines();
        if lines.next()? != "version https://git-lfs.github.com/spec/v1" {
            return None;
        }
        let sha256 = lines.next()?.strip_prefix("oid sha256:")?;
        let size = lines.next()?.strip_prefix("size ")?.parse().ok()?;
        let hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
        (sha256.len() == 64 && sha256.bytes().all(hex)).then(|| Self {
            sha256: sha256.into(),
            size,
        })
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
    use crate::recovery::forge::{command, git};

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
