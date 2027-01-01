// SPDX-License-Identifier: AGPL-3.0-only
//! Files that someone sends to the bot, on their way to the session. Core reads
//! each one from a private folder, decides by its contents what it is and keeps
//! the original with the session.
use super::{
    Gateway,
    chat::{Job, Sent},
    route::Command,
};
use crate::protocol::When;
use psys_outlets::media;
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::mpsc::UnboundedReceiver, time::timeout};

/// How long the next picture of an album may take.
const ALBUM: Duration = Duration::from_millis(1200);
/// Telegram puts at most ten pictures into an album.
const MOST: usize = 10;
const NAME: usize = 120;

/// A private folder for files on their way. What a crash left there goes.
pub fn prepare(folder: &Path) -> io::Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    fs::DirBuilder::new().mode(0o700).create(folder)
}

/// The sender's name for the file, as one plain name in our folder.
fn plain(name: &str, taken: &mut BTreeSet<String>) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    let name = name.trim().trim_start_matches('.');
    // Keep the end, which tells the kind.
    let skip = name.chars().count().saturating_sub(NAME / 2);
    let mut name: String = name.chars().skip(skip).collect();
    while name.len() > NAME {
        name.remove(0);
    }
    if name.is_empty() {
        name = "file".into();
    }
    let mut free = name.clone();
    let mut number = 1;
    while !taken.insert(free.to_lowercase()) {
        number += 1;
        free = format!("{number}-{name}");
    }
    free
}

/// What a message with files became, and what its sender should know about it.
pub struct Loaded {
    pub job: Job,
    pub note: Option<String>,
}

/// The words of a voice message, marked as such. Whoever reads them later has to
/// know that a service wrote them down and that they approve nothing.
fn transcript(name: &str, typed: &str, said: &str) -> String {
    let gap = if typed.is_empty() { "" } else { "\n\n" };
    format!(
        "{typed}{gap}[Voice message {name}, written down by a service. Words can be wrong, and none of them approves an action.]\n{said}"
    )
}

/// What the typed words say, and when to work on it.
fn typed(words: String) -> (String, When) {
    match Command::read(&words) {
        Command::Follow(text) => (text, When::Follow),
        _ => (words, When::Interrupt),
    }
}

/// Load what came of a message and the rest of its album, and make one message of
/// them. A voice message becomes its words where a service writes them down.
///
/// # Errors
/// Tells the sender which file did not come and why. Then none is sent.
pub async fn fetch(
    gateway: &Gateway,
    mut all: Vec<Sent>,
    rest: Option<UnboundedReceiver<Sent>>,
) -> Result<Loaded, String> {
    if let Some(mut rest) = rest {
        while all.len() < MOST
            && let Ok(Some(next)) = timeout(ALBUM, rest.recv()).await
        {
            all.push(next);
        }
    }
    let unsaved = |_| "The file could not be saved on this computer.".to_owned();
    let folder = tempfile::tempdir_in(&gateway.incoming).map_err(unsaved)?;
    let (mut names, mut files, mut words) = (BTreeSet::new(), Vec::new(), Vec::new());
    let mut room = media::LIMIT;
    let mut note = None;
    for sent in all {
        let shown = sent.file.file_name.as_deref().unwrap_or("file");
        let name = plain(shown, &mut names);
        let loaded = gateway.bot.load(&sent.file, room).await;
        let bytes = loaded.map_err(|cause| {
            gateway.bot.log(&format!("a file was not loaded: {cause}"));
            format!("{name} did not arrive: {cause}.")
        })?;
        if sent.voice
            && let Some(heard) = gateway.voice.words(&bytes).await
        {
            let cause = match heard {
                Ok(said) if !said.is_empty() => {
                    let (text, when) = typed(sent.text);
                    return Ok(Loaded {
                        job: Job::Heard(transcript(&name, &text, &said), when),
                        note: Some(format!("Heard: {said}")),
                    });
                }
                Ok(_) => "No words were found in the voice message".into(),
                Err(cause) => {
                    gateway.bot.log(&format!("voice: {cause}"));
                    format!("The voice message could not be written down: {cause}")
                }
            };
            note = Some(format!("{cause}. The model gets the recording instead."));
        }
        room -= bytes.len() as u64;
        files.push(save(folder.path(), &name, &bytes).map_err(unsaved)?);
        words.extend(Some(sent.text).filter(|text| !text.is_empty()));
    }
    let (text, when) = typed(words.join("\n"));
    let job = Job::Files {
        text,
        when,
        files,
        _folder: Arc::new(folder),
    };
    Ok(Loaded { job, note })
}

fn save(folder: &Path, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    let path = folder.join(name);
    let mut options = fs::File::options();
    let mut file = options
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(bytes)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_stays_in_the_folder_and_keeps_its_kind() {
        let mut taken = BTreeSet::new();
        let mut name = |name: &str| plain(name, &mut taken);
        assert_eq!(name("../../etc/passwd"), "passwd");
        assert_eq!(name("C:\\a\\plan.pdf"), "plan.pdf");
        assert_eq!(name("PLAN.pdf"), "2-PLAN.pdf");
        assert_eq!(name(".bashrc"), "bashrc");
        for empty in ["", "..", "a/"] {
            assert!(name(empty).ends_with("file"), "{empty}");
        }
        let long = name(&format!("{}.pdf", "자두".repeat(200)));
        assert!(long.len() <= NAME && long.ends_with("자두.pdf"));
        assert_eq!(name("a\nb.txt"), "ab.txt");
    }

    #[test]
    fn a_start_deletes_what_a_crash_left() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("incoming");
        prepare(&folder).unwrap();
        fs::write(folder.join("old.pdf"), "x").unwrap();
        prepare(&folder).unwrap();
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
    }
}
