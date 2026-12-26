// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_record::Sessions;
use psyche_types::{Entry, Owner, SessionKey, events::Event};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn parent() -> SessionKey {
    SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: "parent".into(),
    }
}

// The caller has reaped the original process. Each check must likewise exit
// before the next prefix is restored in the original session directory.
pub(crate) fn each(root: &Path, mut check: impl FnMut(bool)) {
    let sessions = root.join("sessions");
    let key = parent();
    let entries = Sessions::at(&sessions).entries(&key).unwrap();
    let stop = entries
        .items
        .iter()
        .find(|i| matches!(i.event, Entry::Loop(Event::Stop)))
        .unwrap();
    let end = entries
        .items
        .iter()
        .find(|i| {
            i.run == stop.run && matches!(&i.event, Entry::Ended { why, .. } if why == "Stopped")
        })
        .unwrap();
    let (path, original) = journal(&sessions, &key);
    // One physical line commits all its logical records, including those
    // omitted from Entries. Preserve the exact bytes covered by the checksum.
    let mut offset = 0;
    for line in original.split_inclusive(|&b| b == b'\n') {
        offset += line.len();
        let batch: Value = serde_json::from_slice(line).unwrap();
        let first = batch["seq"].as_u64().unwrap();
        let last = first + batch["lines"].as_array().unwrap().len() as u64 - 1;
        if last < stop.seq {
            continue;
        }
        eprintln!("reopening after batch {first}..={last}, end at {}", end.seq);
        fs::write(&path, &original[..offset]).unwrap();
        let completed = last >= end.seq;
        check(completed);
        if completed {
            return;
        }
    }
    panic!("missing stopped batch");
}

pub(crate) fn journal(sessions: &Path, key: &SessionKey) -> (PathBuf, Vec<u8>) {
    fs::read_dir(sessions)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .flat_map(|dir| fs::read_dir(dir).unwrap())
        .map(|file| file.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .find_map(|path| {
            let bytes = fs::read(&path).unwrap();
            let first = bytes.split(|&b| b == b'\n').next().unwrap();
            let batch: Value = serde_json::from_slice(first).unwrap();
            (batch["session"]["name"] == key.name).then_some((path, bytes))
        })
        .unwrap()
}
