// SPDX-License-Identifier: AGPL-3.0-only
//! What the offline commands of the sibling core say about recorded sessions.
use crate::transcript::Entry;
use serde::Deserialize;
use std::{
    path::Path,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

const LISTED: usize = 20;

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Recent {
    pub number: usize,
    pub id: String,
    pub name: Option<String>,
    /// The first line the person wrote.
    pub about: Option<String>,
    pub folder: Option<String>,
    pub last_ms: u64,
    pub end: Option<String>,
    pub damaged: bool,
    /// Opened in the folder this program works on.
    #[serde(skip)]
    pub here: bool,
}

impl Recent {
    /// What a person recognizes it by.
    pub fn title(&self) -> &str {
        let name = self.name.as_deref().or(self.about.as_deref());
        name.filter(|name| !name.is_empty()).unwrap_or(&self.id)
    }

    /// Whether `wanted` is its ID, its name or its number in the list.
    pub fn is(&self, wanted: &str) -> bool {
        !wanted.is_empty()
            && (self.id == wanted
                || self.name.as_deref() == Some(wanted)
                || wanted.parse() == Ok(self.number))
    }

    pub fn when_and_where(&self) -> String {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |now| now.as_millis() as u64);
        let mut text = ago(now.saturating_sub(self.last_ms) / 1000);
        let folder = self.folder.as_deref().map(Path::new);
        if let Some(name) = folder.and_then(Path::file_name).filter(|_| !self.here) {
            text = format!("{text}, in {}", name.to_string_lossy());
        }
        text
    }
}

fn ago(seconds: u64) -> String {
    let (count, unit) = match seconds {
        0..60 => return "just now".into(),
        60..3600 => (seconds / 60, "minute"),
        3600..86_400 => (seconds / 3600, "hour"),
        _ => (seconds / 86_400, "day"),
    };
    format!("{count} {unit}{} ago", if count == 1 { "" } else { "s" })
}

/// Run one of the core's commands that need no model.
fn ask(core: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new(core)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    Err(cause(&String::from_utf8_lossy(&output.stderr)))
}

/// The last line the core printed before it gave up.
pub fn cause(stderr: &str) -> String {
    let last = stderr.lines().rev().find(|line| !line.trim().is_empty());
    let last = last.unwrap_or("Psyche Core gave no reason.");
    last.strip_prefix("psyche: ").unwrap_or(last).into()
}

/// Sessions worth returning to, those of `folder` first and the latest first.
/// One in which nobody spoke has nothing to return to.
pub fn load(core: &Path, folder: &Path) -> Result<Vec<Recent>, String> {
    let folder = folder.canonicalize().unwrap_or_else(|_| folder.into());
    Ok(parse(&ask(core, &["sessions", "--jsonl"])?, &folder))
}

fn parse(lines: &str, folder: &Path) -> Vec<Recent> {
    let mut sessions: Vec<Recent> = lines
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .filter(|s: &Recent| !s.damaged && (s.about.is_some() || s.name.is_some()))
        .collect();
    for session in &mut sessions {
        session.here = session.folder.as_deref().map(Path::new) == Some(folder);
    }
    sessions.sort_by_key(|session| !session.here);
    sessions
}

/// Copy a closed session. Without an ID, find a free one.
pub fn fork(core: &Path, from: &str, to: Option<String>) -> Result<String, String> {
    let to = match to {
        Some(to) => to,
        None => {
            let taken = ask(core, &["sessions", "--jsonl"])?;
            let ids: Vec<_> = taken
                .lines()
                .filter_map(|line| serde_json::from_str::<Recent>(line).ok())
                .map(|session| session.id)
                .collect();
            free_name(from, |id| ids.iter().any(|taken| taken == id))
        }
    };
    ask(core, &["fork", from, &to])?;
    Ok(to)
}

fn free_name(from: &str, taken: impl Fn(&str) -> bool) -> String {
    // A new ID has at most 111 bytes. IDs are ASCII.
    let base = &from[..from.len().min(100)];
    let names =
        std::iter::once(format!("{base}-fork")).chain((2..).map(|n| format!("{base}-fork{n}")));
    names.into_iter().find(|name| !taken(name)).unwrap()
}

/// The rows of `/sessions`.
pub fn sheet(sessions: &[Recent], current: &str) -> Vec<Entry> {
    if sessions.is_empty() {
        return vec![Entry::Text("No earlier conversations yet.".into())];
    }
    let mut rows = vec![Entry::Title("Recent conversations".into())];
    for session in sessions.iter().take(LISTED) {
        let state = match session.end.as_deref() {
            Some("Answer") => "done",
            Some("Stopped") => "stopped",
            Some(_) => "ended early",
            None => "unfinished",
        };
        let open = if session.id == current {
            ", open here"
        } else {
            ""
        };
        rows.push(Entry::Pair(
            format!("{}  {}", session.number, session.id),
            format!(
                "{}  ({state}{open}, {})",
                session.title(),
                session.when_and_where()
            ),
        ));
    }
    rows.push(Entry::Text(
        "Open one with /resume and its number or ID.".into(),
    ));
    rows
}

/// The rows of `/cache`, from the summary line of `psyche cache`.
pub fn cache(core: &Path, session: &str) -> Result<Vec<Entry>, String> {
    Ok(cache_sheet(&ask(core, &["cache", session])?))
}

fn cache_sheet(table: &str) -> Vec<Entry> {
    // The total includes delegated work. Without any, only the conversation is there.
    let summary = |name: &str| {
        let mut lines = table.lines().rev();
        lines.find(|line| line.split('\t').next() == Some(name))
    };
    let line = summary("total").or_else(|| summary("conversation"));
    let field = |name: &str| {
        line.into_iter()
            .flat_map(|line| line.split('\t'))
            .find_map(|part| part.strip_prefix(name)?.strip_prefix('='))
            .unwrap_or("?")
    };
    if field("accepted") == "0" {
        return vec![Entry::Text("No model calls in this session yet.".into())];
    }
    let count = |name: &str| field(name).parse::<u64>().ok();
    let mut rows = vec![Entry::Title("Cache use of this session".into())];
    let mut add = |name: &str, value: String| rows.push(Entry::Pair(name.into(), value));
    add("Model calls", field("accepted").into());
    if let (Some(plain), Some(read), Some(written)) =
        (count("plain"), count("read"), count("written"))
    {
        let input = plain + read + written;
        let share = (read * 100).checked_div(input).unwrap_or(0);
        add(
            "Read from cache",
            format!("{read} tokens, {share}% of input"),
        );
    } else {
        add("Read from cache", format!("{} tokens", field("read")));
    }
    add("Written to cache", format!("{} tokens", field("written")));
    add("Not cached", format!("{} tokens", field("plain")));
    add("Output", format!("{} tokens", field("output")));
    add("Cache misses", field("misses").into());
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_conversations_with_words_are_offered_and_this_folder_comes_first() {
        let line = |id: &str, about: &str, folder: &str| {
            format!(
                r#"{{"number":1,"id":"{id}","name":null,"about":{about},"folder":"{folder}","started_ms":1,"last_ms":2,"end":null,"damaged":false}}"#
            )
        };
        let lines = [
            line("else", r#""Jam""#, "/else"),
            line("empty", "null", "/work"),
            line("here", r#""Bread""#, "/work"),
        ]
        .join("\n");
        let sessions = parse(&lines, Path::new("/work"));
        let ids: Vec<_> = sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["here", "else"]);
        assert_eq!(sessions[0].title(), "Bread");
        assert!(sessions[1].when_and_where().ends_with(" days ago, in else"));
    }

    #[test]
    fn a_copy_gets_the_first_free_name_within_the_limit() {
        assert_eq!(free_name("s", |_| false), "s-fork");
        assert_eq!(free_name("s", |id| id == "s-fork"), "s-fork2");
        assert!(free_name(&"s".repeat(128), |_| false).len() <= 111);
    }

    #[test]
    fn cache_use_reads_the_total_and_keeps_unknown_counts_unknown() {
        let table = "REQUEST\tTRY\nconversation\taccepted=2\tplain=10\tread=30\twritten=60\toutput=5\tmisses=1\trejected=0\n";
        let rows = |table: &str| {
            let rows = cache_sheet(table).into_iter();
            rows.filter_map(|row| match row {
                Entry::Pair(name, value) => Some(format!("{name}: {value}")),
                _ => None,
            })
            .collect::<Vec<_>>()
        };
        assert_eq!(rows(table)[1], "Read from cache: 30 tokens, 30% of input");
        let children = format!(
            "{table}total\taccepted=3\tplain=?\tread=5+?\twritten=0\toutput=1\tmisses=0\trejected=0\n"
        );
        assert_eq!(
            rows(&children)[..2],
            ["Model calls: 3", "Read from cache: 5+? tokens"]
        );
        assert!(rows("conversation\taccepted=0\n").is_empty());
    }

    #[test]
    fn the_core_explains_itself_in_its_last_line() {
        assert_eq!(
            cause("note\npsyche: session is busy\n\n"),
            "session is busy"
        );
        assert!(!cause("").is_empty());
    }
}
