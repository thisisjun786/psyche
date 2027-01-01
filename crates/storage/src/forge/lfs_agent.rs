// SPDX-License-Identifier: AGPL-3.0-only
//! How the client of Git LFS reaches the large-file store from a working folder
//! on the same computer, where no server has to run. It starts a program of the
//! host for each transfer, which is [`answer`], and asks for the versions it needs.
use super::{
    Error, Result,
    folder::{Beside, Source},
    git,
    pointer::{Form, Pointer},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
};

/// Names the store to Git LFS. Nobody resolves it: the program answers instead.
const STORE: &str = "https://psyche.invalid/large-files";
const NAME: &str = "psyche";

/// Let Git LFS run `program` with `args` for the files of this folder. A folder
/// that has another host as its `origin` keeps the files of that one.
///
/// # Errors
/// The settings of the folder cannot be written.
pub fn prepare(folder: &Path, program: &str, args: &str) -> Result<()> {
    if git(folder, &["config", "remote.origin.url"], b"").is_ok() {
        return Ok(());
    }
    for (name, value) in [
        ("remote.origin.lfsurl", STORE),
        (&format!("lfs.{STORE}.standalonetransferagent"), NAME),
        (&format!("lfs.customtransfer.{NAME}.path"), program),
        (&format!("lfs.customtransfer.{NAME}.args"), args),
    ] {
        git(folder, &["config", name, value], b"")?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
enum Asked {
    Init,
    Download { oid: String, size: u64 },
    Upload { oid: String },
    Terminate,
}

async fn download(folder: &Path, source: &Source, pointer: &Pointer) -> Result<PathBuf> {
    let mut reading = source.open(pointer).await?;
    // Git LFS renames the file into its own folder, so it is made on that disk.
    let waiting = Beside::of(folder)?.lfs_waiting();
    fs::create_dir_all(&waiting)?;
    let path = waiting.join(format!("psyche-{}", uuid::Uuid::new_v4()));
    let mut file = fs::File::create_new(&path)?;
    let written = async {
        while let Some(piece) = reading.next().await? {
            file.write_all(&piece)?;
        }
        Ok(())
    };
    let written: Result<()> = written.await;
    if let Err(error) = written {
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(path)
}

/// Answer one transfer process of Git LFS until it ends.
///
/// # Errors
/// Git LFS does not speak the protocol of its custom transfers.
pub async fn answer(
    folder: &Path,
    source: Option<&Source>,
    input: impl BufRead,
    out: &mut impl Write,
) -> io::Result<()> {
    for line in input.lines() {
        let complete = |oid: &str, found: std::result::Result<PathBuf, String>| match found {
            Ok(path) => json!({"event":"complete","oid":oid,"path":path}),
            Err(why) => {
                json!({"event":"complete","oid":oid,"error":{"code":1,"message":why}})
            }
        };
        let said: Value = match serde_json::from_str(&line?)? {
            Asked::Init => match source {
                Some(_) => json!({}),
                None => json!({"error":{"code":1,"message":"this folder has no large-file store"}}),
            },
            Asked::Download { oid, size } => {
                let pointer = Pointer {
                    form: Form::Lfs,
                    sha256: oid,
                    size,
                };
                let found = match source {
                    Some(source) => download(folder, source, &pointer).await,
                    None => Err(Error::Mismatch("no large-file store".into())),
                };
                complete(&pointer.sha256, found.map_err(|error| error.to_string()))
            }
            // `git push` sends to another host, which would then miss the file.
            Asked::Upload { oid } => complete(
                &oid,
                Err(
                    "psyche git push sends this file. For another host as origin, \
                     run git config --unset remote.origin.lfsurl first"
                        .into(),
                ),
            ),
            Asked::Terminate => return Ok(()),
        };
        writeln!(out, "{said}")?;
        out.flush()?;
    }
    Ok(())
}
