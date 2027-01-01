// SPDX-License-Identifier: AGPL-3.0-only
use super::{Attempt, Outlet};
use psys_outlets::{
    Owner,
    commit::Unsure,
    model::{Format, Receipt, Reset},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::PathBuf,
};

#[derive(Default, Debug)]
pub struct Report {
    pub attempts: Vec<Attempt>,
    pub damaged: usize,
}

/// How far a reader that follows one owner's attempts has come.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mark {
    /// Lines up to this number are of no interest.
    known: u64,
    line: u64,
    offset: u64,
}

impl Mark {
    /// For a reader that has every line up to this number. The first call counts
    /// them once.
    #[must_use]
    pub fn behind(line: u64) -> Self {
        Self {
            known: line,
            ..Self::default()
        }
    }
}

/// Use the same root as `Sessions::at`. No session key, writer or live
/// transport is needed to read an owner's measurements.
pub struct FileReceipts(PathBuf);

#[cfg(unix)]
fn restrict(file: &File, allowed: u32) -> io::Result<()> {
    // A creation mode has no effect on an existing file. Only remove access.
    let mode = file.metadata()?.permissions().mode() & 0o7777;
    if mode & !allowed != 0 {
        file.set_permissions(fs::Permissions::from_mode(mode & allowed))?;
    }
    Ok(())
}

impl FileReceipts {
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self::below(root.into().join("engine-receipts"))
    }

    pub(super) fn below(folder: PathBuf) -> Self {
        Self(folder)
    }

    pub fn path(&self, owner: &Owner) -> PathBuf {
        use std::fmt::Write;
        let mut path = self.0.clone();
        // Separate components and use only lowercase hex, including for
        // names containing path separators or differing only in case.
        for part in [owner.product(), owner.person(), owner.agent()] {
            let mut encoded = String::new();
            for byte in part.bytes() {
                write!(encoded, "{byte:02x}").expect("writing to a string");
            }
            path.push(encoded);
        }
        path.with_extension("jsonl")
    }

    fn open(&self, owner: &Owner, append: bool) -> io::Result<File> {
        let path = self.path(owner);
        let parent = path.parent().expect("owner directory");
        let mut options = File::options();
        options.read(true).create(append).append(append);
        let mut dirs = fs::DirBuilder::new();
        dirs.recursive(true);
        #[cfg(unix)]
        {
            options.mode(0o600);
            dirs.mode(0o700);
        }
        if append {
            dirs.create(parent)?;
        }
        #[cfg(unix)]
        {
            // Restrict only our tree, never the caller's sessions directory.
            let mut folder = self.0.clone();
            restrict(&File::open(&folder)?, 0o700)?;
            for part in parent.strip_prefix(&self.0).expect("receipt subtree") {
                folder.push(part);
                restrict(&File::open(&folder)?, 0o700)?;
            }
        }
        let file = options.open(path)?;
        #[cfg(unix)]
        restrict(&file, 0o600)?;
        Ok(file)
    }

    pub fn read(&self, owner: &Owner) -> io::Result<Report> {
        let (attempts, damaged) = parsed(self, owner)?;
        Ok(Report { attempts, damaged })
    }

    /// The next attempts after `mark`, each with the number of its own line. It
    /// moves `mark` behind them and reads nothing before it again. A damaged line
    /// has a number too. One that is still being written waits for the next call.
    ///
    /// # Errors
    /// If the file cannot be read.
    pub fn after(
        &self,
        owner: &Owner,
        mark: &mut Mark,
        limit: usize,
    ) -> io::Result<Vec<(u64, Attempt)>> {
        let mut file = match self.open(owner, false) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        if file.metadata()?.len() < mark.offset {
            // Another file is in its place. Count its lines from the start.
            (mark.line, mark.offset) = (0, 0);
        }
        file.seek(SeekFrom::Start(mark.offset))?;
        let mut lines = BufReader::new(file);
        let (mut found, mut text) = (Vec::new(), Vec::new());
        while found.len() < limit {
            text.clear();
            let read = lines.read_until(b'\n', &mut text)?;
            if text.pop() != Some(b'\n') {
                break;
            }
            mark.line += 1;
            mark.offset += read as u64;
            if mark.line > mark.known
                && let Ok(attempt) = serde_json::from_slice(&text)
            {
                found.push((mark.line, attempt));
            }
        }
        Ok(found)
    }

    /// The newest attempts, for a view that asks often. It reads at most
    /// `bytes` from the end, so a long history costs no more than a short one.
    pub fn recent(&self, owner: &Owner, bytes: u64) -> io::Result<Vec<Attempt>> {
        let mut file = match self.open(owner, false) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let start = file.metadata()?.len().saturating_sub(bytes);
        file.seek(SeekFrom::Start(start))?;
        let mut tail = Vec::new();
        file.take(bytes).read_to_end(&mut tail)?;
        // A read that starts inside the file starts inside a line, which does not parse.
        Ok(tail
            .split(|byte| *byte == b'\n')
            .filter_map(|line| serde_json::from_slice(line).ok())
            .collect())
    }

    pub(super) fn write(&self, owner: &Owner, receipt: &impl Serialize) -> io::Result<()> {
        self.write_unless(owner, receipt, |_| Ok(false)).map(drop)
    }

    /// Append unless this engine already has a receipt of the same step, and say
    /// which it was. Nobody else can write between the look and the append, so
    /// several processes that learn of one send leave one receipt.
    ///
    /// # Errors
    /// The file could not be read or written.
    pub fn append_once(&self, owner: &Owner, attempt: &Attempt) -> Result<bool, Unsure> {
        #[derive(Deserialize)]
        struct Name {
            engine: String,
            step: String,
        }
        let known = |file: &File| {
            for line in BufReader::new(file).split(b'\n') {
                // A damaged line names nothing.
                let name = serde_json::from_slice::<Name>(&line?);
                if name.is_ok_and(|one| one.engine == attempt.engine && one.step == attempt.step) {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        self.write_unless(owner, attempt, known)
            .map_err(|e| Unsure(format!("engine receipt: {e}")))
    }

    fn write_unless(
        &self,
        owner: &Owner,
        receipt: &impl Serialize,
        known: impl FnOnce(&File) -> io::Result<bool>,
    ) -> io::Result<bool> {
        let mut line = serde_json::to_vec(receipt)?;
        line.push(b'\n');
        let mut file = self.open(owner, true)?;
        file.lock()?;
        if known(&file)? {
            return Ok(false);
        }
        // Isolate a torn tail so it cannot swallow the next complete line.
        if file.metadata()?.len() != 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                file.write_all(b"\n")?;
            }
        }
        file.write_all(&line)?;
        Ok(true)
    }
}

/// Every line of an owner's file and how many of them could not be read.
pub(super) fn parsed<T: DeserializeOwned>(
    files: &FileReceipts,
    owner: &Owner,
) -> io::Result<(Vec<T>, usize)> {
    let (mut found, mut damaged) = (Vec::new(), 0);
    let file = match files.open(owner, false) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((found, damaged)),
        Err(e) => return Err(e),
    };
    for line in BufReader::new(file).split(b'\n') {
        match serde_json::from_slice(&line?) {
            Ok(receipt) => found.push(receipt),
            Err(_) => damaged += 1,
        }
    }
    Ok((found, damaged))
}

impl Outlet for FileReceipts {
    fn append(&self, owner: &Owner, attempt: &Attempt) -> Result<(), Unsure> {
        self.write(owner, attempt)
            .map_err(|e| Unsure(format!("engine receipt: {e}")))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Format")]
enum StoredFormat {
    #[serde(rename = "anthropic-messages")]
    Messages,
    #[serde(rename = "openai-responses")]
    Responses,
}

mod reset {
    use super::*;
    pub fn serialize<S: serde::Serializer>(
        reason: &Option<Reset>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        reason
            .map(|r| match r {
                Reset::Shortened => "shortened",
                Reset::ModelChanged => "model_changed",
                Reset::Withdrawn => "withdrawn",
            })
            .serialize(serializer)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Reset>, D::Error> {
        match Option::<String>::deserialize(d)?.as_deref() {
            None => Ok(None),
            Some("shortened") => Ok(Some(Reset::Shortened)),
            Some("model_changed") => Ok(Some(Reset::ModelChanged)),
            Some("withdrawn") => Ok(Some(Reset::Withdrawn)),
            Some(_) => Err(serde::de::Error::custom("unknown reset")),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Receipt")]
pub(super) struct Stored {
    #[serde(default)]
    rejected: bool,
    request: u64,
    attempt: u64,
    model: String,
    #[serde(with = "StoredFormat")]
    format: Format,
    sent_ms: u64,
    first_piece_ms: Option<u64>,
    ended_ms: u64,
    plain: Option<u64>,
    read: Option<u64>,
    written: Option<u64>,
    output: Option<u64>,
    actual_model: Option<String>,
    account: Option<String>,
    front_len: usize,
    front: [u8; 32],
    #[serde(with = "reset")]
    reset: Option<Reset>,
    miss_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cost_usd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    http_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retry_after_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    route: Option<String>,
}
