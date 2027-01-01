// SPDX-License-Identifier: AGPL-3.0-only
//! The design map of the open folder, if it keeps one. Daedalus checks it. This
//! module only reads the folder's files, writes a decision the person recorded
//! and tells the model what the map asks of it.
use crate::protocol::MapAction;
use psys_harness::design_map::{Checkout, Decision, DecisionKind, DesignMap, Format};
use psys_outlets::BoxFuture;
use psys_outlets::outlets::{Cx, Heard, HeardIn, Plug, PlugError};
use psys_types::{Entry, Item, Note, Seen};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const FOLDER: &str = ".design-map";
const MAP: &str = ".design-map/map.json";
/// Far above any map a person can keep, and no file worth waiting for.
const MAX_FILE: u64 = 8 * 1024 * 1024;

/// The journal's name for the map's status.
pub(crate) const NOTE: &str = "design-map";
const COMMANDS: &str = " The person can open a card for you with `/map brief ID` and record a \
    decision with `/map record`.";
const BROKEN: &str = "This folder has a design map in .design-map/ that does not pass its checks. \
    Do not rely on its status or build from its cards until the person has seen `/map check`.";
const GONE: &str = "This folder no longer has a design map.";
const NONE: &str = "This folder has no design map (.design-map/map.json).";

pub(crate) struct Files<'a>(pub &'a Path);

impl Files<'_> {
    /// Links may stay inside the folder but never lead out of it.
    fn inside(&self, path: &str) -> io::Result<Option<PathBuf>> {
        let full = match self.0.join(path).canonicalize() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            full => full?,
        };
        if !full.starts_with(self.0.canonicalize()?) {
            return Err(io::Error::other("the path leads out of the folder"));
        }
        Ok(Some(full))
    }

    pub fn bytes(&self, path: &str) -> io::Result<Option<Vec<u8>>> {
        let Some(full) = self.inside(path)? else {
            return Ok(None);
        };
        let meta = fs::metadata(&full)?;
        if !meta.is_file() || meta.len() > MAX_FILE {
            return Err(io::Error::other("not a regular file of a readable size"));
        }
        let mut bytes = Vec::new();
        fs::File::open(full)?
            .take(MAX_FILE)
            .read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    }
}

impl Checkout for Files<'_> {
    fn read(&self, path: &str) -> io::Result<Option<String>> {
        let text = self.bytes(path)?.map(String::from_utf8).transpose();
        text.map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    fn exists(&self, path: &str) -> bool {
        self.0.join(path).exists()
    }

    fn list(&self, path: &str) -> io::Result<Vec<String>> {
        let Some(full) = self.inside(path)?.filter(|full| full.is_dir()) else {
            return Ok(Vec::new());
        };
        fs::read_dir(full)?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect()
    }
}

/// Replace a file in one step, so a stopped write never leaves half a map.
fn write(folder: &Path, path: &str, text: &str) -> io::Result<()> {
    let target = folder.join(path);
    let plain = |path: &Path, dir: bool| {
        fs::symlink_metadata(path).is_ok_and(|m| if dir { m.is_dir() } else { m.is_file() })
    };
    if !plain(&folder.join(FOLDER), true) || !plain(&target, false) {
        return Err(io::Error::other("a link or a missing file"));
    }
    let mut draft = tempfile::NamedTempFile::new_in(folder.join(FOLDER))?;
    draft.write_all(text.as_bytes())?;
    draft
        .as_file()
        .set_permissions(fs::metadata(&target)?.permissions())?;
    draft.as_file().sync_all()?;
    draft.persist(target)?;
    Ok(())
}

pub(crate) fn present(folder: &Path) -> bool {
    folder.join(MAP).exists()
}

/// What the model needs to know about the map, or nothing without one.
fn note(folder: &Path) -> Option<String> {
    present(folder).then(|| match DesignMap::load(&Files(folder)) {
        Ok(map) => map.guide() + COMMANDS,
        Err(_) => BROKEN.into(),
    })
}

/// The note to add when a session opens. Silent in a folder without a map and
/// when the conversation already holds the current status.
pub(crate) fn on_open(items: &[Item], folder: &Path) -> Option<String> {
    let last = items.iter().rev().find_map(|item| match &item.event {
        Entry::Note(name, note) if name == NOTE => Some(note.text.as_str()),
        _ => None,
    });
    let current = match (note(folder), last) {
        (None, None) => return None,
        (current, _) => current.unwrap_or_else(|| GONE.into()),
    };
    (last != Some(current.as_str())).then_some(current)
}

/// Tells the model with the next message when a recovered answer had to finish
/// first. It reads the map then, because the person may have changed it since.
pub(crate) struct Recovered(pub Mutex<Option<PathBuf>>);

impl Plug<Heard> for Recovered {
    fn name(&self) -> &str {
        NOTE
    }

    fn at<'a>(&'a self, _: &'a HeardIn, _: &'a Cx) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async {
            let mut pending = self.0.lock().map_err(|_| PlugError(NOTE.into()))?;
            let text = pending
                .take()
                .map(|folder| note(&folder).unwrap_or_else(|| GONE.into()));
            Ok(text
                .map(|text| Note {
                    text,
                    from: vec![],
                    seen: Seen::ModelOnly,
                })
                .into_iter()
                .collect())
        })
    }
}

/// The outcome of a `/map` command.
pub(crate) struct Reply {
    pub ok: bool,
    pub text: String,
    /// Notes for the model, by journal name.
    pub notes: Vec<(&'static str, String)>,
}

pub(crate) fn run(folder: &Path, action: MapAction) -> Reply {
    let (ok, text, notes) = match act(folder, action) {
        Ok((text, notes)) => (true, text, notes),
        Err(text) => (false, text, Vec::new()),
    };
    Reply { ok, text, notes }
}

type Done = (String, Vec<(&'static str, String)>);

fn act(folder: &Path, action: MapAction) -> Result<Done, String> {
    if !present(folder) {
        return Err(NONE.into());
    }
    let files = Files(folder);
    let load = || DesignMap::load(&files).map_err(|e| e.to_string());
    match action {
        MapAction::Status => Ok((load()?.overview(), Vec::new())),
        MapAction::Check => {
            let map = load()?;
            let text = format!(
                "The design map is valid: {} cards, {} decisions, {} evidence files.",
                map.map().items.len(),
                map.decisions().len(),
                map.evidence().len()
            );
            Ok((text, Vec::new()))
        }
        MapAction::Brief { card } => {
            let map = load()?;
            let text = map
                .brief(&card, Format::Agent)
                .map_err(|e| format!("{e}. See /map for the open cards."))?;
            let note = format!("The person opened this design map card:\n\n{text}");
            Ok((text, vec![("design-map-card", note)]))
        }
        MapAction::Record { entry, aligned } => record(folder, &entry, aligned),
    }
}

/// One conversation records at a time. The lock is on the folder itself, so it
/// leaves no file behind and ends with the process that holds it.
fn turn(folder: &Path) -> Result<fs::File, String> {
    let dir = fs::File::open(folder.join(FOLDER))
        .map_err(|e| format!("Cannot open {FOLDER}: {e}. Nothing was saved."))?;
    dir.try_lock().map_err(|e| match e {
        fs::TryLockError::WouldBlock => {
            "Another conversation is recording in this design map. Nothing was saved. Try again."
                .to_owned()
        }
        fs::TryLockError::Error(e) => format!("Cannot lock {FOLDER}: {e}. Nothing was saved."),
    })?;
    Ok(dir)
}

fn record(folder: &Path, entry: &str, aligned: bool) -> Result<Done, String> {
    let files = Files(folder);
    let entry = entry.trim();
    let text = if entry.starts_with('{') {
        entry.to_owned()
    } else {
        files
            .read(entry)
            .map_err(|e| format!("Cannot read {entry}: {e}"))?
            .ok_or_else(|| format!("There is no file {entry} in this folder."))?
    };
    let decision = Decision::parse(&text).map_err(|e| e.to_string())?;
    let _turn = turn(folder)?;
    let before = note(folder);
    let map = DesignMap::load(&files).map_err(|e| e.to_string())?;
    let next = map
        .record(&files, &decision, aligned)
        .map_err(|e| e.to_string())?;
    // An editor may have saved since the map was read. Never undo its work.
    let now = DesignMap::load(&files).map_err(|e| e.to_string())?;
    if (now.map_json(), now.decisions_json()) != (map.map_json(), map.decisions_json()) {
        return Err("The design map changed while recording. Nothing was saved. Try again.".into());
    }
    for (path, text) in next.writes(&decision) {
        write(folder, path, &text)
            .map_err(|e| format!("Cannot save {path}: {e}. Repeat the command to finish."))?;
    }
    let kind = match decision.kind {
        DecisionKind::Gate => "an open gate",
        DecisionKind::Changed | DecisionKind::Decided => "a decision",
    };
    let cards = decision.item_ids.join(", ");
    let shown = format!("Recorded {kind} {} on {cards}.", decision.id);
    let mut notes = vec![(
        "design-map-decision",
        format!(
            "The person recorded {kind} in the design map for {cards}. {}: {}",
            decision.title, decision.now
        ),
    )];
    let after = note(folder);
    if after != before {
        notes.extend(after.map(|text| (NOTE, text)));
    }
    Ok((shown, notes))
}
