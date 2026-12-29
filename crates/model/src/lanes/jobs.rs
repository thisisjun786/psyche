// SPDX-License-Identifier: AGPL-3.0-only
//! The open image requests of this computer, in one file. Each line is one
//! change. A line is on disk before the caller goes on.
use psyche_outlets::image::{Job, JobError, Jobs, OpenJob, Ticket};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::PathBuf,
};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Line {
    Begun {
        ticket: String,
        request: String,
    },
    Accepted {
        ticket: String,
        id: String,
        poll: String,
    },
    Settled {
        ticket: String,
    },
}

struct Entry {
    ticket: String,
    request: String,
    job: Option<Job>,
    settled: bool,
}

/// It holds digests, job names and the addresses that report on them. It
/// never holds a prompt, a picture or a key.
pub struct FileJobs {
    path: PathBuf,
}

impl FileJobs {
    /// Keep the file in a folder that only this account can read. Processes
    /// that share a provider account can share the file.
    #[must_use]
    pub const fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Run `change` while no other process can change the file.
    fn with<T>(
        &self,
        change: impl FnOnce(&mut File, Vec<Entry>) -> Result<T, JobError>,
    ) -> Result<T, JobError> {
        let storage = |_| JobError::Storage;
        let mut options = File::options();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&self.path).map_err(storage)?;
        file.lock().map_err(storage)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut rights = file.metadata().map_err(storage)?.permissions();
            if rights.mode() & 0o077 != 0 {
                rights.set_mode(0o600);
                file.set_permissions(rights).map_err(storage)?;
            }
        }
        // Whoever created the file may not have reached this point.
        #[cfg(unix)]
        if file.metadata().map_err(storage)?.len() == 0 {
            // The name has to survive a crash as well as the content.
            let folder = self.path.parent().filter(|p| !p.as_os_str().is_empty());
            File::open(folder.unwrap_or(std::path::Path::new(".")))
                .and_then(|folder| folder.sync_all())
                .map_err(storage)?;
        }
        let mut text = Vec::new();
        file.read_to_end(&mut text).map_err(storage)?;
        // A crash can cut the last line. Its caller never went on.
        let whole = text
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |at| at + 1);
        file.set_len(whole as u64).map_err(storage)?;
        file.seek(SeekFrom::End(0)).map_err(storage)?;
        change(&mut file, read(&text[..whole])?)
    }
}

fn read(text: &[u8]) -> Result<Vec<Entry>, JobError> {
    let mut entries: Vec<Entry> = Vec::new();
    for line in text.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
        let line = serde_json::from_slice(line).map_err(|_| JobError::Storage)?;
        match line {
            Line::Begun { ticket, request } => entries.push(Entry {
                ticket,
                request,
                job: None,
                settled: false,
            }),
            Line::Accepted { ticket, id, poll } => {
                find(&mut entries, &ticket)?.job = Some(Job { id, poll });
            }
            Line::Settled { ticket } => find(&mut entries, &ticket)?.settled = true,
        }
    }
    Ok(entries)
}

fn find<'a>(entries: &'a mut [Entry], ticket: &str) -> Result<&'a mut Entry, JobError> {
    let entry = entries.iter_mut().find(|entry| entry.ticket == ticket);
    entry.ok_or(JobError::Unknown)
}

fn append(file: &mut File, line: &Line) -> Result<(), JobError> {
    let mut bytes = serde_json::to_vec(line).map_err(|_| JobError::Storage)?;
    bytes.push(b'\n');
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| JobError::Storage)
}

impl Jobs for FileJobs {
    fn begin(&self, request: &str) -> Result<Ticket, JobError> {
        self.with(|file, entries| {
            let same = |entry: &&Entry| entry.request == request;
            if let Some(open) = entries.iter().filter(same).find(|entry| !entry.settled) {
                return Err(JobError::Open(Ticket(open.ticket.clone())));
            }
            let ticket = format!("{request}-{}", entries.iter().filter(same).count() + 1);
            append(
                file,
                &Line::Begun {
                    ticket: ticket.clone(),
                    request: request.into(),
                },
            )?;
            Ok(Ticket(ticket))
        })
    }

    fn accepted(&self, ticket: &Ticket, job: &Job) -> Result<(), JobError> {
        self.with(|file, mut entries| {
            find(&mut entries, &ticket.0)?;
            append(
                file,
                &Line::Accepted {
                    ticket: ticket.0.clone(),
                    id: job.id.clone(),
                    poll: job.poll.clone(),
                },
            )
        })
    }

    fn settle(&self, ticket: &Ticket) -> Result<(), JobError> {
        self.with(|file, mut entries| {
            if find(&mut entries, &ticket.0)?.settled {
                return Ok(());
            }
            let ticket = ticket.0.clone();
            append(file, &Line::Settled { ticket })
        })
    }

    fn open(&self) -> Result<Vec<OpenJob>, JobError> {
        self.with(|_, entries| {
            let open = entries.into_iter().filter(|entry| !entry.settled);
            Ok(open
                .map(|entry| OpenJob {
                    ticket: Ticket(entry.ticket),
                    request: entry.request,
                    job: entry.job,
                })
                .collect())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_request_survives_a_crash_and_blocks_its_repeat() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("jobs");
        let ticket = FileJobs::new(path.clone()).begin("digest").unwrap();
        let job = Job {
            id: "job".into(),
            poll: "https://api.example/result".into(),
        };
        FileJobs::new(path.clone()).accepted(&ticket, &job).unwrap();
        // A crash in the middle of the next line.
        let mut file = File::options().append(true).open(&path).unwrap();
        file.write_all(b"{\"settled\":{\"tick").unwrap();
        let reopened = FileJobs::new(path.clone());
        assert_eq!(
            reopened.open().unwrap(),
            [OpenJob {
                ticket: ticket.clone(),
                request: "digest".into(),
                job: Some(job)
            }]
        );
        assert_eq!(
            reopened.begin("digest"),
            Err(JobError::Open(ticket.clone()))
        );
        assert!(reopened.begin("another").is_ok());
        reopened.settle(&ticket).unwrap();
        reopened.settle(&ticket).unwrap();
        // The next purchase has a ticket and a receipt of its own.
        assert_ne!(reopened.begin("digest").unwrap(), ticket);
        assert_eq!(
            reopened.settle(&Ticket("none".into())),
            Err(JobError::Unknown)
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let open = std::fs::Permissions::from_mode(0o644);
            std::fs::set_permissions(&path, open).unwrap();
        }
        std::fs::write(&path, "damaged\n").unwrap();
        assert_eq!(reopened.begin("digest"), Err(JobError::Storage));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}
