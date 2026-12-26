// SPDX-License-Identifier: MIT
use super::{Attempt, Outlet};
use psyche_outlets::{
    Owner,
    commit::Unsure,
    model::{Format, Receipt, Reset},
};
use serde::{Deserialize, Serialize};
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

/// Use the same root as `Sessions::at`. No session key, writer or live
/// transport is needed to read an owner's measurements.
pub struct FileReceipts(PathBuf);

impl FileReceipts {
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self(root.into().join("engine-receipts"))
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

    pub fn read(&self, owner: &Owner) -> io::Result<Report> {
        let mut report = Report::default();
        let file = match File::open(self.path(owner)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(report),
            Err(e) => return Err(e),
        };
        for line in BufReader::new(file).split(b'\n') {
            match serde_json::from_slice(&line?) {
                Ok(attempt) => report.attempts.push(attempt),
                Err(_) => report.damaged += 1,
            }
        }
        Ok(report)
    }

    fn write(&self, owner: &Owner, attempt: &Attempt) -> io::Result<()> {
        let mut line = serde_json::to_vec(attempt)?;
        line.push(b'\n');
        let path = self.path(owner);
        fs::create_dir_all(path.parent().expect("owner directory"))?;
        let mut file = File::options()
            .create(true)
            .read(true)
            .append(true)
            .open(path)?;
        file.lock()?;
        // Isolate a torn tail so it cannot swallow the next complete line.
        if file.metadata()?.len() != 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                file.write_all(b"\n")?;
            }
        }
        file.write_all(&line)
    }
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
}
