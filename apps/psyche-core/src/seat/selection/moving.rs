// SPDX-License-Identifier: AGPL-3.0-only
//! Bring the engine records of a folder from their file into PostgreSQL.
//!
//! The file counts until the folder is bound, and PostgreSQL from then on. A stop at
//! any point leaves one of the two whole, and the next start goes on from there.
use super::{Exit, Failure, FileSeat, PostgresSeat, unavailable};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

const FILE: &str = "engines.json";

/// Copy the file into `seat`, which nothing else uses yet, and keep a second name for
/// it. Returns the number of records, or `None` if the file holds nothing.
///
/// The caller keeps every other session out of the folder.
pub(super) async fn engines(dir: &Path, seat: &PostgresSeat) -> Result<Option<usize>, Failure> {
    let path = dir.join(FILE);
    if !path.try_exists().map_err(unavailable)? {
        return Ok(None);
    }
    let reading = tokio::task::spawn_blocking(move || {
        if !FileSeat::has_state(&path)? {
            return Ok(None);
        }
        FileSeat::open(path)?.contents().map(Some)
    });
    let read: Result<_, psys_types::Unsure> = reading.await.map_err(unavailable)?;
    let Some(contents) = read.map_err(unavailable)? else {
        return Ok(None);
    };
    seat.take_over(&contents).await.map_err(|error| {
        let cause = error.0;
        Failure::new(
            Exit::Session,
            format!("the engine records could not move into PostgreSQL, and their file is unchanged: {cause}"),
        )
    })?;
    keep(dir).map_err(unavailable)?;
    Ok(Some(contents.records.len()))
}

/// The names under which earlier files are kept, in order.
fn names(dir: &Path) -> impl Iterator<Item = PathBuf> {
    let first = dir.join(format!("{FILE}.imported"));
    (1_u32..).map(move |n| match n {
        1 => first.clone(),
        n => first.with_added_extension(n.to_string()),
    })
}

fn same(a: &Path, b: &Path) -> io::Result<bool> {
    Ok(fs::metadata(a)?.len() == fs::metadata(b)?.len() && fs::read(a)? == fs::read(b)?)
}

/// Give the file a second name that stays when the first one goes.
fn keep(dir: &Path) -> io::Result<()> {
    let path = dir.join(FILE);
    for name in names(dir) {
        if name.try_exists()? {
            if same(&path, &name)? {
                return Ok(());
            }
            continue;
        }
        if fs::hard_link(&path, &name).is_err() {
            fs::copy(&path, &name)?;
            File::open(&name)?.sync_all()?;
        }
        return File::open(dir)?.sync_all();
    }
    Ok(())
}

/// In a bound folder, drop the first name of a file that was moved. Another file with
/// records stays, and a person is told.
pub(super) fn put_away(dir: &Path) -> io::Result<()> {
    let path = dir.join(FILE);
    let gone = |error: &io::Error| error.kind() == io::ErrorKind::NotFound;
    if !path.try_exists()? {
        return Ok(());
    }
    for name in names(dir) {
        if !name.try_exists()? {
            break;
        }
        match same(&path, &name) {
            Ok(false) => {}
            Ok(true) => {
                return match fs::remove_file(&path) {
                    Err(error) if !gone(&error) => Err(error),
                    _ => File::open(dir)?.sync_all(),
                };
            }
            // Another start of this folder did it meanwhile.
            Err(error) if gone(&error) => return Ok(()),
            Err(error) => return Err(error),
        }
    }
    if FileSeat::has_state(&path).unwrap_or(true) {
        eprintln!(
            "psyche: this folder keeps its engine records in PostgreSQL, so this file is not read: {}",
            path.display()
        );
    }
    Ok(())
}
