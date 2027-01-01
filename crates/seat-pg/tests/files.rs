// SPDX-License-Identifier: AGPL-3.0-only
//! The originals of conversations in the large-file store, through the same
//! interface as those beside the journals.
mod common;

use base64::{Engine, engine::general_purpose::STANDARD};
use common::{client, config, name};
use psys_ledger_pg::files::{Originals, owner_key};
use psys_outlets::{
    BoxFuture,
    media::Attachment,
    store::{Files, Library, Pieces},
};
use psys_storage::large_files::{LargeFiles, catalog::Catalog};
use psys_types::{FileRef, Owner};
use std::{fs, io, path::Path, sync::Arc};

/// The pieces of a film, or an error after this many.
struct Film(u64, Option<u64>);

fn piece(at: u64) -> Vec<u8> {
    vec![at as u8; 60_000]
}

impl Pieces for Film {
    fn next(&mut self) -> BoxFuture<'_, io::Result<Option<Vec<u8>>>> {
        let at = self.0;
        self.0 += 1;
        let next = match self.1 {
            Some(stop) if at == stop => Err(io::ErrorKind::ConnectionReset.into()),
            _ => Ok((at < 20).then(|| piece(at))),
        };
        Box::pin(async { next })
    }
}

fn person(name: &str) -> Owner {
    Owner::new("files", name, "agent").unwrap()
}

async fn originals(root: &Path, journal: &str) -> Originals {
    client().await;
    let files = Arc::new(LargeFiles::built_in(root.to_owned()));
    let catalog = Catalog::open(config(), files).await.unwrap();
    Originals::new(Arc::new(catalog), journal)
}

async fn opened(files: &dyn Files, file: &FileRef) -> io::Result<Option<Vec<u8>>> {
    let Some(mut pieces) = files.open(file).await.unwrap() else {
        return Ok(None);
    };
    let mut whole = vec![];
    while let Some(piece) = pieces.next().await? {
        whole.extend(piece);
    }
    Ok(Some(whole))
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn an_owner_reads_back_what_came_in_pieces_and_nobody_else_does() {
    let root = tempfile::tempdir().unwrap();
    let originals = originals(root.path(), "one").await;
    let (ann, bob) = (person(&name("ann")), person(&name("bob")));
    let (of_ann, of_bob) = (originals.of(&ann), originals.of(&bob));
    let whole: Vec<u8> = (0..20).flat_map(piece).collect();

    let cut = of_ann.add("a.mp4", "video/mp4", Box::new(Film(0, Some(9))));
    assert!(cut.await.is_err());
    assert!(!root.path().join("files").exists());
    let sent = of_ann.add("a.mp4", "video/mp4", Box::new(Film(0, None)));
    let (files, hold) = sent.await.unwrap();
    hold.commit();
    let film = &files[0];
    assert_eq!((film.size, &*film.name), (1_200_000, "a.mp4"));
    assert_eq!(opened(&*of_ann, film).await.unwrap().unwrap(), whole);
    let text = of_ann.load(film).await.unwrap().unwrap();
    assert_eq!(STANDARD.decode(&*text).unwrap(), whole);
    assert!(of_bob.load(film).await.unwrap().is_none());
    assert!(opened(&*of_bob, film).await.unwrap().is_none());

    // The same note of both is one object, and each lets go of it alone.
    let note = || Attachment {
        name: "note.txt".into(),
        mime: "text/plain".into(),
        bytes: b"a note"[..].into(),
    };
    let (files, _) = of_ann.put(vec![note()]).await.unwrap();
    of_bob.put(vec![note()]).await.unwrap();
    assert_eq!(fs::read_dir(root.path().join("files")).unwrap().count(), 2);
    let live = vec![film.sha256.clone(), "not a file".into()];
    originals.keep(&ann, live).await.unwrap();
    assert!(of_ann.load(&files[0]).await.unwrap().is_none());
    assert!(of_bob.load(&files[0]).await.unwrap().is_some());
    assert!(of_ann.load(film).await.unwrap().is_some());

    // Another session folder of the same person on this database has the film
    // too. It finds nothing that it needs and lets go of its own alone.
    let second = self::originals(root.path(), "two").await;
    let of_second = second.of(&ann);
    let again = of_second.add("a.mp4", "video/mp4", Box::new(Film(0, None)));
    again.await.unwrap().1.commit();
    second.keep(&ann, vec![]).await.unwrap();
    assert!(of_ann.load(film).await.unwrap().is_some());

    let path = root.path().join("files").join(&film.sha256);
    let mut damaged = whole;
    damaged[700_000] ^= 1;
    fs::write(&path, damaged).unwrap();
    assert!(of_ann.load(film).await.unwrap().is_none());
    assert!(opened(&*of_ann, film).await.is_err());
    fs::remove_file(path).unwrap();
    assert!(of_ann.load(film).await.unwrap().is_none());
    assert!(opened(&*of_ann, film).await.unwrap().is_none());
    assert_ne!(owner_key(&ann), owner_key(&bob));
}
