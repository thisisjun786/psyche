// SPDX-License-Identifier: AGPL-3.0-only
//! The one name of a project. Rules, memory and open questions all use it, so
//! what was learned in one worktree holds in the next.
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// A stable name for the project of a folder: its repository, so that every
/// worktree and subfolder shares it, or else the folder itself. It holds no
/// part of the path.
#[must_use]
pub fn id(folder: &str) -> String {
    let folder = real(Path::new(folder));
    let root = repository(&folder).unwrap_or(folder);
    base16ct::lower::encode_string(&Sha256::digest(root.as_os_str().as_encoded_bytes()))[..16]
        .into()
}

/// The same name, but only for a folder in a repository. Record it where the
/// folder can be a worktree that is removed later, since nothing tells then. A
/// folder without one may still become a repository.
#[must_use]
pub fn of_repository(folder: &str) -> Option<String> {
    repository(&real(Path::new(folder))).map(|_| id(folder))
}

/// The top of the checkout that holds this folder, or the folder itself. Each
/// worktree has its own.
#[must_use]
pub fn top(folder: &Path) -> PathBuf {
    let folder = real(folder);
    let top = folder.ancestors().find(|dir| dir.join(".git").exists());
    top.unwrap_or(&folder).into()
}

/// The folders under which an earlier version may have kept records of this
/// project, since it told every folder apart: this one as given and as it
/// really is, and the main folder and every worktree of its repository.
#[must_use]
pub fn folders(folder: &str) -> Vec<String> {
    let here = real(Path::new(folder));
    let mut found = vec![PathBuf::from(folder), here.clone()];
    if let Some(git) = repository(&here) {
        found.extend(git.parent().map(Path::to_owned));
        let trees = fs::read_dir(git.join("worktrees")).into_iter().flatten();
        // Each names the `.git` file of its folder.
        let trees = trees
            .flatten()
            .filter_map(|tree| fs::read_to_string(tree.path().join("gitdir")).ok());
        found.extend(trees.filter_map(|git| Path::new(git.trim()).parent().map(Path::to_owned)));
    }
    let mut names: Vec<_> = found
        .into_iter()
        .filter_map(|path| path.into_os_string().into_string().ok())
        .collect();
    names.sort();
    names.dedup();
    names
}

fn real(folder: &Path) -> PathBuf {
    folder.canonicalize().unwrap_or_else(|_| folder.into())
}

/// The Git folder that every worktree of a repository shares.
fn repository(folder: &Path) -> Option<PathBuf> {
    let git = folder.ancestors().map(|dir| dir.join(".git"));
    let git = git.into_iter().find(|git| git.exists())?;
    let shared = || {
        let text = fs::read_to_string(&git).ok()?;
        let dir = git
            .with_file_name("")
            .join(text.strip_prefix("gitdir:")?.trim());
        let common = fs::read_to_string(dir.join("commondir")).ok()?;
        dir.join(common.trim()).canonicalize().ok()
    };
    Some(shared().unwrap_or(git))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktrees_share_a_project_and_folders_do_not() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let at = |name: &str| root.join(name);
        let own = at("main/.git/worktrees/side");
        fs::create_dir_all(&own).unwrap();
        fs::create_dir_all(at("main/src")).unwrap();
        fs::create_dir_all(at("side")).unwrap();
        fs::create_dir_all(at("other")).unwrap();
        fs::write(own.join("commondir"), "../..\n").unwrap();
        fs::write(
            own.join("gitdir"),
            format!("{}\n", at("side/.git").display()),
        )
        .unwrap();
        fs::write(at("side/.git"), format!("gitdir: {}\n", own.display())).unwrap();
        let text = |name: &str| at(name).to_str().unwrap().to_owned();
        let name = |folder: &str| id(&text(folder));
        assert_eq!(name("main"), name("main/src"));
        assert_eq!(name("main"), name("side"));
        assert_ne!(name("main"), name("other"));
        let shared = |folder: &str| of_repository(&text(folder));
        assert_eq!(shared("side"), Some(name("main")));
        assert_eq!(shared("other"), None);
        for (folder, of) in [("main/src", "main"), ("side", "side"), ("other", "other")] {
            assert_eq!(top(&at(folder)), at(of));
        }
        assert_eq!(name("other"), name("other"));

        assert_eq!(folders(&text("side")), [text("main"), text("side")]);
        let all = [text("main"), text("main/src"), text("side")];
        assert_eq!(folders(&text("main/src")), all);
        assert_eq!(folders(&text("other")), [text("other")]);
    }

    /// Stored rules carry this name. A change of the rule would lose them.
    #[test]
    fn the_name_of_a_stored_project_never_changes() {
        assert_eq!(id("/no/such/folder"), "1237cdc01b21d3ec");
    }
}
