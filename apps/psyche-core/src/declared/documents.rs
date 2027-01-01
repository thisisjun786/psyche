// SPDX-License-Identifier: AGPL-3.0-only
//! The documents that a declared space reads: text files in the folder of the conversation that
//! people write for people. Code, data and hidden files are left alone.
use super::folder;
use psys_kit::{exclusions::Exclusions, project};
use psys_outlets::{At, BoxFuture, run::WorkerError};
use psys_world::space::board::{Materials, Original, Versions};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

const KINDS: [&str; 10] = [
    "md", "markdown", "txt", "rst", "adoc", "org", "tex", "csv", "tsv", "html",
];
/// The longest beginning of a document that is read.
const BYTES: u64 = 64 * 1024;
/// More documents than these are not followed, the first ones by name are.
const MOST: usize = 1_000;
/// Somebody may still be writing.
const SETTLED_MS: u128 = 3_000;

/// Size and time of a file with the version of its text. None for no readable text.
type Known = BTreeMap<String, ((u64, u128), Option<String>)>;

pub(crate) struct Documents {
    at: Arc<Place>,
    known: Arc<Mutex<Known>>,
}

struct Place {
    root: PathBuf,
    exclusions: Exclusions,
    name: String,
}

fn digest(parts: &[&str]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update(part.as_bytes());
        digest.update([0]);
    }
    base16ct::lower::encode_string(&digest.finalize())[..32].into()
}

/// The project that a place on a board belongs to, which is where its memories may be used.
pub(crate) fn project_of(place: &str) -> &str {
    place.split('/').next().unwrap_or(place)
}

impl Place {
    fn id(&self, name: &str) -> String {
        digest(&[&self.name, name])
    }

    /// The text as it may be kept, without what the person excluded.
    fn text(&self, name: &str) -> Option<String> {
        let file = std::fs::File::open(self.root.join(name)).ok()?;
        let mut bytes = vec![];
        file.take(BYTES).read_to_end(&mut bytes).ok()?;
        let text = match std::str::from_utf8(&bytes) {
            Ok(text) => text,
            // The limit may have cut the last character.
            Err(e) if bytes.len() as u64 == BYTES && e.valid_up_to() + 4 > bytes.len() => {
                std::str::from_utf8(&bytes[..e.valid_up_to()]).ok()?
            }
            Err(_) => return None,
        };
        let text = self.exclusions.receipt(text.into())?;
        (!text.trim().is_empty()).then_some(text)
    }

    /// Names, sizes and times of the documents that may be named.
    fn list(&self, now: At) -> Option<folder::Files> {
        let may = |name: &str| self.exclusions.receipt(name.into()).as_deref() == Some(name);
        let kind = |name: &str| {
            let kind = Path::new(name).extension()?.to_str()?.to_lowercase();
            Some(KINDS.contains(&&*kind))
        };
        let settled = |time: u128| u128::from(now.0).saturating_sub(time) >= SETTLED_MS;
        let files = folder::list(&self.root)?.into_iter();
        let files = files.filter(|(name, _)| kind(name) == Some(true) && may(name));
        let files = files.take(MOST);
        Some(files.filter(|(_, (_, time))| settled(*time)).collect())
    }
}

impl Documents {
    pub fn new(root: &Path, exclusions: Exclusions) -> Self {
        // Two worktrees of one project hold different versions of the same file at once.
        let folder = root.to_string_lossy();
        let name = format!("{}/{}", project::id(&folder), digest(&[&folder]));
        Self {
            at: Arc::new(Place {
                root: root.into(),
                exclusions,
                name,
            }),
            known: Arc::default(),
        }
    }

    async fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Place, &mut Known) -> Option<T> + Send + 'static,
    ) -> Result<Option<T>, WorkerError> {
        let (at, known) = (self.at.clone(), self.known.clone());
        let read = tokio::task::spawn_blocking(move || {
            read(
                &at,
                &mut known.lock().unwrap_or_else(PoisonError::into_inner),
            )
        });
        read.await
            .map_err(|_| WorkerError("cannot read the documents".into()))
    }
}

impl Materials for Documents {
    fn place(&self) -> String {
        self.at.name.clone()
    }

    fn versions(&self, now: At) -> BoxFuture<'_, Result<Option<Versions>, WorkerError>> {
        Box::pin(self.read(move |at, known| {
            let files = at.list(now)?;
            let mut versions = Versions::new();
            let mut next = Known::new();
            for (name, is) in files {
                let old = known.remove(&name).filter(|(was, _)| *was == is);
                let (is, version) = old.unwrap_or_else(|| {
                    let text = at.text(&name);
                    (is, text.map(|text| digest(&[&text])))
                });
                if let Some(version) = &version {
                    versions.insert(at.id(&name), version.clone());
                }
                next.insert(name, (is, version));
            }
            *known = next;
            Some(versions)
        }))
    }

    fn open<'a>(
        &'a self,
        id: &'a str,
        version: &'a str,
    ) -> BoxFuture<'a, Result<Option<Original>, WorkerError>> {
        let (id, version) = (id.to_owned(), version.to_owned());
        Box::pin(self.read(move |at, known| {
            let (name, ((_, time), _)) = known.iter().find(|(name, _)| at.id(name) == id)?;
            let text = at.text(name).filter(|text| digest(&[text]) == version)?;
            let title = Path::new(name).file_stem()?.to_string_lossy().into_owned();
            Some(Original {
                address: name.clone(),
                title,
                text,
                at: At(u64::try_from(*time).unwrap_or(u64::MAX)),
            })
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn documents_are_read_as_they_settle_and_everything_else_is_left_alone() {
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let owner = crate::index::owner();
        let exclusions = Exclusions::open_with_log(home.path(), &owner, None).unwrap();
        let write = |name: &str, text: &[u8]| {
            let path = root.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("notes/plan.md", b"The launch is in May.");
        for (name, text) in [
            ("src/main.rs", "fn main() {}"),
            (".env.md", "KEY=1"),
            ("node_modules/a/README.md", "x"),
            ("empty.md", " "),
        ] {
            write(name, text.as_bytes());
        }
        write("picture.txt", &[0xff, 0xfe, 0x00]);
        let documents = Documents::new(root.path(), exclusions.clone());
        let soon = crate::live::Wall.now();
        // Somebody may still be writing.
        let none = documents.versions(soon).await.unwrap().unwrap();
        assert!(none.is_empty());
        let later = At(soon.0 + 60_000);
        let first = documents.versions(later).await.unwrap().unwrap();
        let [(id, version)] = &first.iter().collect::<Vec<_>>()[..] else {
            panic!("{first:?}")
        };
        let plan = documents.open(id, version).await.unwrap().unwrap();
        assert_eq!(plan.address, "notes/plan.md");
        assert_eq!(
            (&*plan.title, &*plan.text),
            ("plan", "The launch is in May.")
        );
        assert!(!id.contains('/') && !version.contains('/'));
        // The same words saved again are the same version, and others are another.
        write("notes/plan.md", b"The launch is in May.");
        assert_eq!(documents.versions(later).await.unwrap().unwrap(), first);
        write("notes/plan.md", b"The launch is in June.");
        let second = documents.versions(later).await.unwrap().unwrap();
        assert_ne!(second[*id], first[*id]);
        assert_eq!(documents.open(id, version).await.unwrap(), None);
        // The same folder is the same place, and its project is known.
        let again = Documents::new(root.path(), exclusions);
        assert_eq!(again.place(), documents.place());
        let project = project::id(&root.path().to_string_lossy());
        assert_eq!(project_of(&again.place()), project);
        // The longest part that is read ends with a whole character.
        write("long.md", "\u{ac00}".repeat(40_000).as_bytes());
        let all = documents.versions(later).await.unwrap().unwrap();
        assert_eq!(all.len(), 2);
    }

    use psys_model::Clock as _;
}
