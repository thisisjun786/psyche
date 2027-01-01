// SPDX-License-Identifier: AGPL-3.0-only
//! Files that Git only points to. Git LFS commits a few lines that name the
//! bytes, and keeps the bytes themselves outside the history.
use super::{Error, output};
use std::path::{Path, PathBuf};
use std::process::Command;

/// A pointer is never longer than this.
pub(crate) const LONGEST: u64 = 1024;
/// So few that every question fits into the pipe before the first answer.
const AT_ONCE: usize = 256;

/// What a pointer says about the bytes it stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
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
    pub fn object(&self, work: &Path) -> PathBuf {
        let folder = work.join(".git/lfs/objects");
        let (first, second) = (&self.sha256[..2], &self.sha256[2..4]);
        folder.join(first).join(second).join(&self.sha256)
    }
}

/// Every pointer in the index that `git` asks about, with its name.
pub(super) fn find(git: impl Fn(&[&str]) -> Command) -> Result<Vec<(String, Pointer)>, Error> {
    let ask = |args: &[&str], ids: &[&str]| {
        let lines: String = ids.iter().map(|id| format!("{id}\n")).collect();
        output(git(args), lines.as_bytes())
    };
    let list = ["ls-files", "-s", "-z", "--", ":(top,attr:filter=lfs)"];
    let list = String::from_utf8(output(git(&list), b"")?).map_err(|_| super::invalid())?;
    // `<mode> <id> <stage>\t<path>`
    let files: Vec<(&str, &str)> = list
        .split('\0')
        .filter_map(|entry| entry.split_once('\t'))
        .filter_map(|(about, name)| Some((about.split(' ').nth(1)?, name)))
        .collect();
    let mut found = Vec::new();
    for files in files.chunks(AT_ONCE) {
        let ids: Vec<_> = files.iter().map(|(id, _)| *id).collect();
        let sizes = ask(&["cat-file", "--batch-check=%(objectsize)"], &ids)?;
        let sizes = String::from_utf8_lossy(&sizes).into_owned();
        let short: Vec<_> = files
            .iter()
            .zip(sizes.lines())
            .filter_map(|(file, size)| Some((file, size.parse::<usize>().ok()?)))
            .filter(|(_, size)| *size as u64 <= LONGEST)
            .collect();
        let ids: Vec<_> = short.iter().map(|((id, _), _)| *id).collect();
        let text = ask(&["cat-file", "--batch=%(objectsize)"], &ids)?;
        let mut rest = text.as_slice();
        for ((_, name), size) in short {
            // `<size>\n<content>\n`
            let start = size.to_string().len() + 1;
            let content = rest.get(start..start + size).ok_or_else(super::invalid)?;
            if let Some(pointer) = Pointer::parse(content) {
                found.push(((*name).to_owned(), pointer));
            }
            rest = rest.get(start + size + 1..).ok_or_else(super::invalid)?;
        }
    }
    Ok(found)
}
