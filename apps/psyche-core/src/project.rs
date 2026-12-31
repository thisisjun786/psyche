// SPDX-License-Identifier: AGPL-3.0-only
//! What changed in the working folder while the agent waited. The core looks for
//! itself, whether or not any space is attached, and tells the model at the next
//! words. It makes no model call, writes nothing, never speaks to the person and
//! is silent when there is nothing new.
use crate::guides::quoted_path;
use crate::note;
use look::{Entry, Repository, State, Work, look};
use psys_outlets::{
    BoxFuture,
    outlets::{Cx, Ended, EndedIn, Heard, HeardIn, Look, Note, Plug, PlugError, Seen},
};
use psys_types::SessionKey;
use std::{path::Path, path::PathBuf, sync::Arc};
use tokio::sync::{Mutex, oneshot};

mod look;

const HEARD: &str = "project.changed";
/// Its name in journals of earlier releases.
const HEARD_BEFORE: &str = "cradle.project";
const ENDED: &str = "project.ended";
/// Names in one line. The rest is counted.
const NAMES: usize = 8;
const NAME_CHARS: usize = 160;

/// `setting` is the person's own choice. Without one, the bundled product has the
/// check. Another product, whose agents may do no work in a folder, has to ask for
/// it. No engine takes part in it, so a selection of engines changes nothing.
pub(crate) fn wanted(setting: Option<bool>, product: &str) -> bool {
    setting.unwrap_or(product == "psyche")
}

/// Whether a recorded note of this name is an earlier check.
pub(crate) fn told(name: &str) -> bool {
    name == HEARD || name == HEARD_BEFORE
}

type Seeing = oneshot::Receiver<Option<Work>>;

#[derive(Default)]
struct Turns {
    /// The first words of this process have come.
    begun: bool,
    /// The words that started the current run and what they were given. Later
    /// changes during that run are the agent's own.
    running: Option<(String, Vec<Note>)>,
    /// How the last run left the project.
    left: Option<Seeing>,
}

#[derive(Clone)]
pub(crate) struct Project {
    key: SessionKey,
    folder: PathBuf,
    /// The last note of an earlier process in this conversation.
    told: Option<String>,
    turns: Arc<Mutex<Turns>>,
}

impl Project {
    pub(crate) fn new(key: SessionKey, folder: &Path, told: Option<String>) -> Self {
        Self {
            key,
            folder: folder.into(),
            told,
            turns: Arc::default(),
        }
    }

    /// Off the runtime's own threads, so neither typing nor an exit waits for it.
    fn see(&self) -> Seeing {
        let (send, seen) = oneshot::channel();
        let folder = self.folder.clone();
        let _ = std::thread::Builder::new().spawn(move || {
            let _ = send.send(look(&folder));
        });
        seen
    }

    async fn heard(&self, words: &str) -> Vec<Note> {
        let mut turns = self.turns.lock().await;
        if let Some((first, notes)) = &turns.running {
            // The host asks again for the same words after shortening history.
            return if first == words {
                notes.clone()
            } else {
                vec![]
            };
        }
        turns.running = Some((words.into(), vec![]));
        let opening = !std::mem::replace(&mut turns.begun, true);
        let left = match turns.left.take() {
            Some(seen) => seen.await.ok().flatten(),
            None => None,
        };
        // Without a view of the last turn's end nobody can say what is new.
        if left.is_none() && !opening {
            return vec![];
        }
        let Ok(Some(now)) = self.see().await else {
            return vec![];
        };
        let known = |told: &String| told.contains(&snapshot(&now));
        if opening && self.told.as_ref().is_some_and(known) {
            return vec![];
        }
        let notes: Vec<_> = briefing(&now, left.as_ref())
            .map(|text| {
                note::background(Note {
                    text,
                    from: vec![],
                    seen: Seen::ModelOnly,
                })
            })
            .into_iter()
            .collect();
        turns.running = Some((words.into(), notes.clone()));
        notes
    }
}

impl Plug<Heard> for Project {
    fn name(&self) -> &str {
        HEARD
    }
    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async {
            if input.session != self.key.name || input.owner != self.key.owner {
                return Ok(vec![]);
            }
            Ok(self.heard(&input.words).await)
        })
    }
}

impl Plug<Ended> for Project {
    fn name(&self) -> &str {
        ENDED
    }
    fn at<'a>(&'a self, input: &'a EndedIn, _: &'a Cx) -> BoxFuture<'a, Result<Look, PlugError>> {
        Box::pin(async {
            if input.session.as_ref() == Some(&self.key.name) && input.owner == self.key.owner {
                let mut turns = self.turns.lock().await;
                turns.running = None;
                turns.left = Some(self.see());
            }
            Ok(Look::Nothing)
        })
    }
}

fn quoted(path: &str) -> String {
    let mut short: String = path.chars().take(NAME_CHARS).collect();
    if short.len() < path.len() {
        short.push('…');
    }
    quoted_path(Path::new(&short))
}

/// The most recently changed first. Deleted files come last.
fn list(title: &str, mut files: Vec<(&String, Option<&Entry>, &str)>) -> Option<String> {
    if files.is_empty() {
        return None;
    }
    let time = |entry: Option<&Entry>| entry.and_then(|entry| entry.stamp).map(|stamp| stamp.0);
    files.sort_by(|a, b| time(b.1).cmp(&time(a.1)).then_with(|| a.0.cmp(b.0)));
    let names: Vec<_> = files
        .iter()
        .take(NAMES)
        .map(|(path, _, mark)| format!("{}{mark}", quoted(path)))
        .collect();
    let more = match files.len().saturating_sub(NAMES) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    Some(format!(
        "{title} ({}): {}{more}",
        files.len(),
        names.join(", ")
    ))
}

/// The host drops a note that repeats the one before. This line tells a second
/// edit of the same files from the first.
fn snapshot(work: &Work) -> String {
    format!("Snapshot {}.", work.id())
}

fn short(commit: &str) -> &str {
    commit.get(..10).unwrap_or(commit)
}

fn place(repository: &Repository) -> String {
    let at = repository.commit.as_deref().map(short);
    let mut text = match (&repository.branch, at) {
        (Some(branch), Some(at)) => format!("Branch {} at {at}", quoted(branch)),
        (Some(branch), None) => format!("Branch {} without commits", quoted(branch)),
        (None, at) => format!("Detached HEAD at {}", at.unwrap_or("no commit")),
    };
    if let Some(upstream) = &repository.upstream
        && (repository.ahead, repository.behind) != (0, 0)
    {
        text.push_str(&format!(
            ", {} ahead of and {} behind {}",
            repository.ahead,
            repository.behind,
            quoted(upstream)
        ));
    }
    text.push('.');
    text
}

/// What is worth telling, or `None`. `left` is how the last turn left things.
fn briefing(now: &Work, left: Option<&Work>) -> Option<String> {
    let unfinished = now
        .repository
        .as_ref()
        .is_some_and(|repository| repository.underway.is_some() || !now.files.is_empty());
    if left.map_or(!unfinished, |left| now.id() == left.id()) {
        return None;
    }
    let mut lines =
        vec!["Project check of the working folder. It only read and changed nothing.".to_owned()];
    if let Some(repository) = &now.repository {
        lines.push(place(repository));
        if let Some(underway) = repository.underway {
            lines.push(format!("Unfinished {underway}."));
        }
        let of = |wanted: fn(State) -> bool| {
            now.files
                .iter()
                .filter(|(_, entry)| wanted(entry.state))
                .map(|(path, entry)| (path, Some(entry), ""))
                .collect::<Vec<_>>()
        };
        let staged = |state| matches!(state, State::Tracked { staged: true, .. });
        let unstaged = |state| matches!(state, State::Tracked { unstaged: true, .. });
        lines.extend(
            [
                list("Conflicts", of(|state| state == State::Conflict)),
                list("Staged", of(staged)),
                list("Not staged", of(unstaged)),
                list("Untracked", of(|state| state == State::Untracked)),
            ]
            .into_iter()
            .flatten(),
        );
        if now.files.is_empty() {
            lines.push("No uncommitted changes.".into());
        }
        if repository.stashes > 0 {
            lines.push(format!("Stashes: {}.", repository.stashes));
        }
    }
    if let Some(left) = left {
        let was = left.repository.as_ref();
        if let (Some(was), Some(is)) = (was, &now.repository)
            && (&was.branch, &was.commit) != (&is.branch, &is.commit)
        {
            lines.push(format!("At the end of your last turn: {}", place(was)));
        }
        let paths: std::collections::BTreeSet<_> =
            left.files.keys().chain(now.files.keys()).collect();
        let changed = paths
            .into_iter()
            .filter_map(|path| match (left.files.get(path), now.files.get(path)) {
                (was, is) if was == is => None,
                (_, Some(entry)) if entry.stamp.is_some() => Some((path, Some(entry), "")),
                (_, None) if now.repository.is_some() => Some((path, None, " (no longer pending)")),
                _ => Some((path, None, " (deleted)")),
            })
            .collect();
        lines.extend(list("Changed since your last turn", changed));
    }
    lines.push(snapshot(now));
    lines.push("Use it only where it helps with the request.".into());
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests;
