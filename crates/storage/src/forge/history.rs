// SPDX-License-Identifier: AGPL-3.0-only
use super::{git, init};
use crate::recovery::{Error, Result, ledger::Blocked};
use std::{collections::BTreeMap, path::Path};

fn invalid() -> Error {
    Error::Mismatch("invalid forge history".into())
}

fn text(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| invalid())
}

pub(super) fn oid(bytes: &[u8]) -> Result<&str> {
    let id = text(bytes.strip_suffix(b"\n").unwrap_or(bytes))?;
    if id.len() != 40 || !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(invalid());
    }
    Ok(id)
}

fn write(dir: &Path, kind: &str, data: &[u8]) -> Result<String> {
    let id = git(dir, &["hash-object", "-w", "-t", kind, "--stdin"], data)?;
    Ok(oid(&id)?.to_owned())
}

/// Only write reachable, sanitized objects. Copying a pack or deleting refs
/// would leave withdrawn contents readable by object ID.
pub(super) fn clean(
    source: &Path,
    dest: &Path,
    blocked: &Blocked,
) -> Result<BTreeMap<String, String>> {
    if dest.try_exists().map_err(|_| invalid())?
        || git(source, &["rev-parse", "--is-bare-repository"], b"")? != b"true\n"
        || git(source, &["rev-parse", "--show-object-format"], b"")? != b"sha1\n"
    {
        return Err(invalid());
    }
    let trunk = git(source, &["symbolic-ref", "--no-recurse", "HEAD"], b"")?;
    let trunk = text(&trunk)?.trim_end();
    let refs = git(
        source,
        &["for-each-ref", "--format=%(objectname) %(refname)"],
        b"",
    )?;
    let mut heads = Vec::new();
    for line in text(&refs)?.lines() {
        let (id, name) = line.split_once(' ').ok_or_else(invalid)?;
        heads.push((oid(id.as_bytes())?, name));
    }

    init(dest)?;
    let mut copy = CopyHistory {
        source,
        dest,
        blocked,
        objects: BTreeMap::new(),
    };
    let mut commits = BTreeMap::new();
    let order = git(
        source,
        &["rev-list", "--reverse", "--topo-order", "--all"],
        b"",
    )?;
    for id in text(&order)?.lines() {
        let raw = git(source, &["cat-file", "commit", oid(id.as_bytes())?], b"")?;
        let (tree, mut rest) = first(&raw)?;
        let tree = tree.strip_prefix(b"tree ").ok_or_else(invalid)?;
        let root = copy.tree(oid(tree)?, 0)?.ok_or_else(invalid)?;
        let mut rewritten = format!("tree {root}\n").into_bytes();
        while let Some(line) = rest.strip_prefix(b"parent ") {
            let (parent, tail) = first(line)?;
            let mapped = commits.get(text(parent)?).ok_or_else(invalid)?;
            rewritten.extend(format!("parent {mapped}\n").bytes());
            rest = tail;
        }
        // Keep the identity, timestamps and public message byte for byte.
        rewritten.extend(rest);
        commits.insert(id.to_owned(), write(dest, "commit", &rewritten)?);
    }
    for (id, name) in heads {
        let tip = match commits.get(id) {
            Some(tip) => tip.clone(),
            None => tag(source, dest, id, &commits)?,
        };
        git(dest, &["update-ref", name, &tip], b"")?;
    }
    git(dest, &["symbolic-ref", "HEAD", trunk], b"")?;
    if !git(dest, &["fsck", "--connectivity-only", "--unreachable"], b"")?.is_empty() {
        return Err(invalid());
    }
    commits.retain(|old, new| old != new);
    Ok(commits)
}

/// The first line and what follows it.
fn first(bytes: &[u8]) -> Result<(&[u8], &[u8])> {
    let end = bytes.iter().position(|&b| b == b'\n').ok_or_else(invalid)?;
    Ok((&bytes[..end], &bytes[end + 1..]))
}

/// A tag with a message of its own, on the commit it now stands for.
fn tag(source: &Path, dest: &Path, id: &str, commits: &BTreeMap<String, String>) -> Result<String> {
    let raw = git(source, &["cat-file", "tag", id], b"")?;
    let (object, rest) = first(&raw)?;
    let object = text(object.strip_prefix(b"object ").ok_or_else(invalid)?)?;
    let object = commits.get(object).ok_or_else(invalid)?;
    let tag = [format!("object {object}\n").as_bytes(), rest].concat();
    write(dest, "tag", &tag)
}

struct CopyHistory<'a> {
    source: &'a Path,
    dest: &'a Path,
    blocked: &'a Blocked,
    objects: BTreeMap<String, Option<String>>,
}

impl CopyHistory<'_> {
    fn tree(&mut self, id: &str, depth: usize) -> Result<Option<String>> {
        if depth > super::MAX_DEPTH {
            return Err(invalid());
        }
        let entries = git(self.source, &["ls-tree", "-z", id], b"")?;
        let mut kept = Vec::new();
        for raw in entries.split_inclusive(|&b| b == 0) {
            let entry = raw.strip_suffix(&[0]).ok_or_else(invalid)?;
            let tab = entry.iter().position(|&b| b == b'\t').ok_or_else(invalid)?;
            let (mode, old) = text(&entry[..tab])?.rsplit_once(' ').ok_or_else(invalid)?;
            let old = oid(old.as_bytes())?;
            // A nested repository is a name only. Its commit is not here.
            if mode.ends_with(" commit") {
                kept.extend_from_slice(raw);
                continue;
            }
            if !self.objects.contains_key(old) {
                let mapped = if mode.ends_with(" tree") {
                    self.tree(old, depth + 1)?
                } else {
                    self.blob(old)?
                };
                self.objects.insert(old.to_owned(), mapped);
            }
            if let Some(new) = &self.objects[old] {
                kept.extend_from_slice(format!("{mode} {new}").as_bytes());
                kept.extend_from_slice(&entry[tab..]);
                kept.push(0);
            }
        }
        if depth != 0 && kept.is_empty() && !entries.is_empty() {
            return Ok(None);
        }
        let new = git(self.dest, &["mktree", "--missing", "-z"], &kept)?;
        Ok(Some(oid(&new)?.to_owned()))
    }

    fn blob(&self, id: &str) -> Result<Option<String>> {
        let bytes = git(self.source, &["cat-file", "blob", id], b"")?;
        // Reject the entire direct derivative, including overlapping copies.
        if self.blocked.contains(&bytes) {
            return Ok(None);
        }
        write(self.dest, "blob", &bytes).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery::digest;

    #[test]
    fn rebuilds_all_branches_without_old_objects_or_embedded_copies() -> Result<()> {
        let root = std::env::temp_dir().join(format!("forge-history-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let source = root.join("source");
        let dest = root.join("dest");
        init(&source)?;
        let tree = |entries: &str| {
            let id = git(&source, &["mktree"], entries.as_bytes()).unwrap();
            oid(&id).unwrap().to_owned()
        };
        let commit = |tree: &str, parents: &str| {
            let who = "Forge <forge@example.org> 1700000000 +0000";
            write(
                &source,
                "commit",
                format!("tree {tree}\n{parents}author {who}\ncommitter {who}\n\nsave\n").as_bytes(),
            )
            .unwrap()
        };
        let safe = write(&source, "blob", b"independent")?;
        let original = write(&source, "blob", b"withdrawn\0bytes")?;
        let quote = write(&source, "blob", b"before withdrawn\0bytes after")?;
        let base_tree = tree(&format!("100644 blob {safe}\tkeep\n"));
        let base = commit(&base_tree, "");
        let sub = tree(&format!("100644 blob {original}\tcopy\n"));
        let old = commit(
            &tree(&format!(
                "040000 tree {sub}\tdir\n100644 blob {original}\tnote\n"
            )),
            &format!("parent {base}\n"),
        );
        let later = commit(
            &tree(&format!("100755 blob {quote}\tquote\n")),
            &format!("parent {old}\n"),
        );
        let tip = commit(&base_tree, &format!("parent {old}\nparent {later}\n"));
        for (name, id) in [("main", &tip), ("review", &later), ("stable", &base)] {
            git(
                &source,
                &["update-ref", &format!("refs/heads/{name}"), id],
                b"",
            )?;
        }
        git(&source, &["repack", "-ad"], b"")?;
        let unchanged = root.join("unchanged");
        clean(&source, &unchanged, &Blocked::default())?;
        assert_eq!(
            git(&unchanged, &["rev-parse", "HEAD"], b"")?,
            format!("{tip}\n").as_bytes()
        );
        let mut blocked = Blocked::default();
        let bytes = b"withdrawn\0bytes";
        blocked.insert(digest(&bytes[..8]), bytes.len(), digest(bytes));
        clean(&source, &dest, &blocked)?;
        let read = |spec: &str| git(&dest, &["rev-parse", spec], b"").unwrap();
        assert_eq!(read("stable"), format!("{base}\n").as_bytes());
        assert_eq!(read("main^2"), read("review"));
        assert_eq!(read("main^1"), read("review^"));
        assert_eq!(read("main~2"), read("stable"));
        assert_eq!(git(&dest, &["show", "main:keep"], b"")?, b"independent");
        assert!(git(&dest, &["show", "review:quote"], b"").is_err());
        assert!(git(&dest, &["ls-tree", "main^"], b"")?.is_empty());
        for id in [&original, &quote, &old, &later, &tip, &sub] {
            assert!(git(&dest, &["cat-file", "-e", id], b"").is_err());
        }
        assert!(git(&dest, &["fsck", "--strict", "--unreachable"], b"")?.is_empty());
        // Links, nested repositories and tags stay what they are.
        let link = commit(
            &tree(&format!(
                "120000 blob {safe}\tlink\n160000 commit {base}\tnested\n100644 blob {quote}\tquote\n"
            )),
            &format!("parent {base}\n"),
        );
        let named = write(
            &source,
            "tag",
            format!("object {link}\ntype commit\ntag v1\ntagger F <f@example.org> 1700000000 +0000\n\none\n")
                .as_bytes(),
        )?;
        git(&source, &["update-ref", "refs/heads/main", &link], b"")?;
        git(&source, &["update-ref", "refs/tags/v1", &named], b"")?;
        let linked = root.join("linked");
        clean(&source, &linked, &blocked)?;
        let list = git(&linked, &["ls-tree", "--name-only", "v1"], b"")?;
        assert_eq!(list, b"link\nnested\n");
        std::fs::remove_dir_all(root).unwrap();
        Ok(())
    }
}
