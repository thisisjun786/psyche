// SPDX-License-Identifier: AGPL-3.0-only
//! Large files in a working folder that a person, an agent or a job uses with
//! its own Git. The folder holds the files themselves, and its commits hold
//! pointers. Git runs a filter between the two, which is [`filter`] in the
//! program that the host names to [`prepare`].
use super::{
    Error, Result, git, invalid,
    large::{Staged, Threshold},
    lfs::Hub,
    pointer::{LONGEST, Pointer},
    snapshot,
};
use crate::large_files::{Bucket, CHUNK, LargeFiles, Reading, StoreError};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

/// The name of the filter in the settings of Git.
pub const FILTER: &str = "large-file";
/// The most that one line of the protocol between Git and a filter carries.
const PACKET: usize = 65_516;

/// The bytes that the commits of a folder point to and that it may be alone to have.
pub(super) struct Beside {
    own: Staged,
    lfs: PathBuf,
}

fn shared(folder: &Path) -> Result<PathBuf> {
    let shared = git(folder, &["rev-parse", "--git-common-dir"], b"")?;
    let shared = String::from_utf8(shared).map_err(|_| invalid())?;
    Ok(std::path::absolute(
        folder.join(shared.trim_end_matches('\n')),
    )?)
}

impl Beside {
    pub fn of(folder: &Path) -> Result<Self> {
        let shared = shared(folder)?;
        Ok(Self {
            own: Staged(shared.join("large-files")),
            lfs: snapshot::lfs_objects(folder, &shared),
        })
    }

    pub fn is_empty(&self) -> bool {
        !self.own.0.is_dir() && !self.lfs.is_dir()
    }

    pub fn find(&self, pointer: &Pointer) -> Option<PathBuf> {
        match pointer.stored() {
            Some((sha256, _)) => self.own.find(&sha256),
            None => Some(pointer.object(&self.lfs)).filter(|path| path.is_file()),
        }
    }

    pub fn owns(&self, path: &Path) -> bool {
        path.starts_with(&self.own.0)
    }

    /// Where Git LFS keeps files that are on their way, and clears old ones out.
    pub fn lfs_waiting(&self) -> PathBuf {
        self.lfs.with_file_name("tmp")
    }
}

/// What every file goes through, unless a repository or the person says
/// otherwise, as Git LFS does for its own files.
#[must_use]
pub fn attributes() -> String {
    // The person's own lines, which Git reads from one place only, come last and win.
    let own = snapshot::attributes();
    let own = own.and_then(|path| fs::read_to_string(path).ok());
    format!("* filter={FILTER}\n{}", own.unwrap_or_default())
}

/// Let Git run `program` as the filter of this folder. Without the program Git
/// goes on as if there were no filter.
///
/// # Errors
/// The settings of the folder cannot be written.
pub fn prepare(folder: &Path, program: &str) -> Result<()> {
    let file = shared(folder)?.join("large-file-attributes");
    fs::write(&file, attributes())?;
    let file = file.to_str().ok_or_else(invalid)?;
    git(folder, &["config", "core.attributesFile", file], b"")?;
    let name = format!("filter.{FILTER}.process");
    git(folder, &["config", &name, program], b"")?;
    Ok(())
}

/// Where the bytes of a folder come from, and where new ones go at once.
pub enum Source {
    /// The store on this computer. New bytes wait in the folder for a push.
    Store(LargeFiles),
    /// The Git server of another computer, which a job reaches with its pass.
    Hub(Hub),
}

impl Source {
    /// The bytes behind a pointer of either form.
    pub(super) async fn open(&self, pointer: &Pointer) -> Result<Bytes> {
        let reading = match self {
            Self::Store(store) => {
                let sha256 = pointer.named()?;
                store.open(Bucket::Files, &sha256, pointer.size).await
            }
            Self::Hub(hub) => hub.open(pointer).await,
        };
        Ok(Bytes::Reading(reading.map_err(gone)?))
    }
}

struct Filter<'a> {
    folder: &'a Path,
    source: Option<&'a Source>,
    threshold: Threshold,
}

pub(super) enum Bytes {
    File(fs::File),
    Reading(Reading),
}

fn gone(error: StoreError) -> Error {
    match error {
        StoreError::Store(error) => error.into(),
        other => Error::Mismatch(other.to_string()),
    }
}

impl Filter<'_> {
    /// The pointer that Git commits in place of the content of `name`. `None` to
    /// commit the content itself.
    async fn clean(&self, name: &str, mut content: impl Read) -> Result<Option<String>> {
        let Some(source) = self.source else {
            return Ok(None);
        };
        let limit = self.threshold.bytes();
        let mut start = Vec::new();
        content.by_ref().take(limit + 1).read_to_end(&mut start)?;
        if start.len() as u64 <= limit {
            return Ok(None);
        }
        let own = Beside::of(self.folder)?.own;
        let (pointer, new) = own.add(start.as_slice().chain(content))?;
        let text = pointer.text();
        let path = own.0.join(&pointer.sha256);
        // Git asks again about a file that it only thinks has changed.
        let index = format!(":0:{name}");
        let there = git(self.folder, &["rev-parse", "--verify", &index], b"").ok();
        let id = |bytes: &[u8]| git(self.folder, &["hash-object", "--stdin"], bytes).ok();
        let at = path.to_str().ok_or_else(invalid)?;
        let whole = ["hash-object", "--no-filters", "--", at];
        if there.is_some() && there == git(self.folder, &whole, b"").ok() {
            // The history has the whole file already, from before or from elsewhere.
            // Another file can still wait here with the same bytes.
            if new {
                fs::remove_file(path)?;
            }
            return Ok(None);
        }
        if new && there.is_some() && there == id(text.as_bytes()) {
            // What nobody put here came from the store.
            fs::remove_file(path)?;
            return Ok(Some(text));
        }
        if let Source::Hub(hub) = source {
            hub.send(&pointer, &path).await?;
        }
        Ok(Some(text))
    }

    /// The bytes that Git puts into the folder. `None` to put the content itself.
    async fn smudge(&self, mut content: impl Read) -> Result<Option<Bytes>> {
        let Some(source) = self.source else {
            return Ok(None);
        };
        let mut start = Vec::new();
        content.by_ref().take(LONGEST + 1).read_to_end(&mut start)?;
        let Some(pointer) = Pointer::checked_out(&start) else {
            return Ok(None);
        };
        if pointer.stored().is_none() {
            return Ok(None);
        }
        if let Some(file) = Beside::of(self.folder)?.own.open(&pointer)? {
            return Ok(Some(Bytes::File(file)));
        }
        source.open(&pointer).await.map(Some)
    }
}

impl Bytes {
    pub(super) async fn next(&mut self) -> Result<Option<Vec<u8>>> {
        match self {
            Self::File(file) => {
                let mut chunk = vec![0; CHUNK];
                let read = file.read(&mut chunk)?;
                chunk.truncate(read);
                Ok((read > 0).then_some(chunk))
            }
            Self::Reading(reading) => reading.next().await.map_err(gone),
        }
    }
}

/// One line of the protocol, or `None` at the end of a list.
fn packet(input: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let length = std::str::from_utf8(&length).ok();
    let length = length.and_then(|length| usize::from_str_radix(length, 16).ok());
    match length {
        Some(0) => Ok(None),
        Some(length @ 4..) => {
            let mut bytes = vec![0; length - 4];
            input.read_exact(&mut bytes)?;
            Ok(Some(bytes))
        }
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

fn lines(input: &mut impl Read) -> io::Result<Vec<String>> {
    let mut lines = Vec::new();
    while let Some(line) = packet(input)? {
        let line = String::from_utf8(line).map_err(|_| io::ErrorKind::InvalidData)?;
        lines.push(line.trim_end_matches('\n').to_owned());
    }
    Ok(lines)
}

fn say(out: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    for part in bytes.chunks(PACKET) {
        write!(out, "{:04x}", part.len() + 4)?;
        out.write_all(part)?;
    }
    Ok(())
}

fn end(out: &mut impl Write, lines: &[&str]) -> io::Result<()> {
    for line in lines {
        say(out, format!("{line}\n").as_bytes())?;
    }
    out.write_all(b"0000")?;
    out.flush()
}

/// The content that Git sends, up to the end of its list.
struct Content<'a, R> {
    input: &'a mut R,
    rest: io::Cursor<Vec<u8>>,
    done: bool,
}

impl<R: Read> Read for Content<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        loop {
            let read = self.rest.read(out)?;
            if read > 0 || self.done || out.is_empty() {
                return Ok(read);
            }
            match packet(self.input)? {
                Some(bytes) => self.rest = io::Cursor::new(bytes),
                None => self.done = true,
            }
        }
    }
}

/// Answer one Git command, which asks about each file it writes or reads, until
/// it ends. Without a `source` every file stays as it is. An answer of `error` leaves a file as it is, without a word.
///
/// # Errors
/// Git does not speak the second version of its filter protocol.
pub async fn filter(
    folder: &Path,
    source: Option<&Source>,
    threshold: Threshold,
    input: &mut impl Read,
    out: &mut impl Write,
) -> io::Result<()> {
    let filter = Filter {
        folder,
        source,
        threshold,
    };
    let hello = lines(input)?;
    if hello.first().is_none_or(|line| line != "git-filter-client")
        || !hello.iter().any(|line| line == "version=2")
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    end(out, &["git-filter-server", "version=2"])?;
    lines(input)?;
    end(out, &["capability=clean", "capability=smudge"])?;
    loop {
        let asked = match lines(input) {
            Ok(asked) => asked,
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(error) => return Err(error),
        };
        let field = |name: &str| asked.iter().find_map(|line| line.strip_prefix(name));
        let name = field("pathname=").unwrap_or_default();
        let mut content = Content {
            input: &mut *input,
            rest: io::Cursor::default(),
            done: false,
        };
        let found = match field("command=") {
            Some("clean") => {
                let text = filter.clean(name, &mut content).await;
                text.map(|text| text.map(|text| (text.into_bytes(), None)))
            }
            Some("smudge") => {
                let bytes = filter.smudge(&mut content).await;
                bytes.map(|bytes| bytes.map(|bytes| (Vec::new(), Some(bytes))))
            }
            _ => Ok(None),
        };
        // Git reads the answer only after it has sent everything.
        io::copy(&mut content, &mut io::sink())?;
        let (text, mut bytes) = match found {
            Ok(Some(found)) => found,
            Ok(None) => {
                end(out, &["status=error"])?;
                continue;
            }
            Err(error) => {
                eprintln!("psyche: {name} stays as it is: {error}");
                end(out, &["status=error"])?;
                continue;
            }
        };
        end(out, &["status=success"])?;
        say(out, &text)?;
        let mut whole = true;
        while let Some(more) = &mut bytes {
            match more.next().await {
                Ok(Some(piece)) => say(out, &piece)?,
                Ok(None) => break,
                Err(error) => {
                    eprintln!("psyche: {name} stays as it is: {error}");
                    whole = false;
                    break;
                }
            }
        }
        end(out, &[])?;
        // Nothing more to say keeps the first word.
        end(out, if whole { &[] } else { &["status=error"] })?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::large_files::catalog::pieces;

    /// What the filter answers to one command: its last word and the content.
    async fn ask(work: &Path, source: &Source, command: &str, bytes: &[u8]) -> Option<Vec<u8>> {
        let mut input = Vec::new();
        end(&mut input, &["git-filter-client", "version=2"]).unwrap();
        end(&mut input, &["capability=clean", "capability=smudge"]).unwrap();
        end(
            &mut input,
            &[&format!("command={command}"), "pathname=film"],
        )
        .unwrap();
        say(&mut input, bytes).unwrap();
        end(&mut input, &[]).unwrap();
        let mut out = Vec::new();
        let threshold = Threshold::mebibytes(1).unwrap();
        let mut input = input.as_slice();
        let done = filter(work, Some(source), threshold, &mut input, &mut out);
        done.await.unwrap();
        let mut out = out.as_slice();
        assert_eq!(lines(&mut out).unwrap()[0], "git-filter-server");
        assert_eq!(lines(&mut out).unwrap().len(), 2);
        if lines(&mut out).unwrap() == ["status=error"] {
            assert!(out.is_empty());
            return None;
        }
        let mut content = Vec::new();
        while let Some(part) = packet(&mut out).unwrap() {
            content.extend(part);
        }
        let last = lines(&mut out).unwrap();
        assert!(out.is_empty());
        last.is_empty().then_some(content)
    }

    #[tokio::test]
    async fn new_bytes_wait_for_a_push_and_known_ones_are_not_kept_twice() {
        let dir = tempfile::tempdir().unwrap();
        let (work, root) = (dir.path().join("work"), dir.path().join("store"));
        fs::create_dir(&work).unwrap();
        git(&work, &["init", "--quiet"], b"").unwrap();
        let source = Source::Store(LargeFiles::built_in(root.clone()));
        let film: Vec<u8> = (0..(1 << 20) + 1).map(|at| (at / 11) as u8).collect();
        let clean = async |bytes: &[u8]| ask(&work, &source, "clean", bytes).await;
        let smudge = async |bytes: &[u8]| ask(&work, &source, "smudge", bytes).await;
        let waiting = || fs::read_dir(work.join(".git/large-files")).map_or(0, Iterator::count);
        let index = |bytes: &[u8]| {
            fs::write(work.join("film"), bytes).unwrap();
            git(&work, &["add", "film"], b"").unwrap();
        };
        let text = |bytes: &[u8]| {
            let pointer = Pointer::own(&crate::recovery::digest(bytes), bytes.len() as u64);
            pointer.text().into_bytes()
        };
        // Small files and pointers stay as they are.
        assert_eq!(clean(&film[1..]).await, None);
        assert_eq!(clean(&text(&film)).await, None);
        // So does a large file that the history already has whole.
        index(&film);
        assert_eq!(clean(&film).await, None);
        // The index points to it already, as after a clone.
        index(&text(&film));
        assert_eq!(clean(&film).await, Some(text(&film)));
        assert_eq!(waiting(), 0);

        let mut edited = film.clone();
        edited[0] ^= 1;
        assert_eq!(clean(&edited).await, Some(text(&edited)));
        // Git adds it and then asks again. The only copy stays.
        index(&text(&edited));
        assert_eq!(clean(&edited).await, Some(text(&edited)));
        assert_eq!(waiting(), 1);
        // A file that the history has whole stays so beside another one like it.
        index(&edited);
        assert_eq!(clean(&edited).await, None);
        assert_eq!(waiting(), 1);

        assert_eq!(smudge(&text(&edited)).await, Some(edited));
        assert_eq!(smudge(&text(&film)).await, None);
        let store = LargeFiles::built_in(root.clone());
        let mut bytes = pieces(film.clone().into());
        let added = store.add(Bucket::Files, &mut bytes).await;
        let (sha256, _) = added.unwrap();
        assert_eq!(smudge(&text(&film)).await, Some(film.clone()));
        assert_eq!(smudge(&film).await, None);
        assert_eq!(smudge(b"small").await, None);
        // Damage shows only at the end, and Git then keeps the pointer.
        let mut damaged = film.clone();
        damaged[1 << 19] ^= 1;
        fs::write(root.join("files").join(sha256.to_string()), damaged).unwrap();
        assert_eq!(smudge(&text(&film)).await, None);
    }
}
