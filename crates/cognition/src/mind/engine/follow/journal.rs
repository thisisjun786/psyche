// SPDX-License-Identifier: AGPL-3.0-only
use super::{
    Engine, HashMap, HashSet, Moment, Owner, PAGE, Ref, Said, SourceRef, Talk, WorkerError,
    running, unsure,
};
use crate::mind::{
    form::Acts,
    ports::{ACTION, SHELL_LOOKUP},
};
use psys_outlets::{
    Cancel,
    past::{By, GroupedStretch, Stretch, What},
};

#[derive(Clone)]
pub(super) struct Position {
    pub(super) session: String,
    pub(super) start: u64,
    pub(super) end: u64,
    pub(super) lines: std::sync::Arc<[Ref]>,
}

/// Past has no cursor. Discard indexed revisions a page at a time while
/// replaying stretches, keeping only new text and one clear-detection key.
#[derive(Default)]
pub(super) struct Fresh {
    page: Vec<Said>,
    pub next_place: HashMap<String, u64>,
    pub witness: Option<Ref>,
    pub lines: Vec<(Said, Vec<f32>)>,
}

impl Fresh {
    async fn flush(&mut self, engine: &Engine, owner: &Owner) -> Result<(), WorkerError> {
        if self.page.is_empty() {
            return Ok(());
        }
        let refs: Vec<_> = self.page.iter().map(|l| l.source.clone()).collect();
        let mut known = HashSet::new();
        for line in engine.view.lines(owner, &refs, 0).await.map_err(unsure)? {
            let next = self.next_place.entry(line.session).or_default();
            *next = (*next).max(line.place.saturating_add(1));
            known.insert(line.source);
        }
        self.witness.get_or_insert_with(|| refs[0].clone());
        self.lines.extend(
            self.page
                .drain(..)
                .filter(|l| !known.contains(&l.source))
                .map(|l| (l, vec![])),
        );
        Ok(())
    }
}

pub(super) fn past_time(epoch: Moment, at: psys_outlets::At) -> Moment {
    Moment(epoch.0.saturating_add_unsigned(at.0))
}

pub(super) fn convert(
    owner: &Owner,
    person_label: &str,
    epoch: Moment,
    stretch: Stretch,
    place: &mut u64,
) -> Result<Vec<Said>, WorkerError> {
    let mut lines = Vec::with_capacity(stretch.lines.len());
    for line in stretch.lines {
        let person = matches!(line.what, What::Said { by: By::Person, .. });
        let other = matches!(
            line.what,
            What::Said {
                by: By::Other(_),
                ..
            }
        );
        let (speaker, text) = match line.what {
            What::Said { by, text } => {
                let speaker = match by {
                    By::Person => person_label.to_owned(),
                    By::Agent => owner.agent().to_owned(),
                    By::Other(label) => label,
                };
                (speaker, text)
            }
            What::Did {
                tool,
                args,
                how,
                text,
            } => {
                let only_looked = tool == "shell" && only_looks(&args.0);
                let tool = if only_looked { SHELL_LOOKUP } else { &tool };
                (format!("{ACTION}{tool}:{how:?}"), text)
            }
            What::Noted { .. } => continue,
        };
        // PostgreSQL keeps no NUL, which output such as that of `find -print0` has. A
        // space is as long, so every quote stays where it was.
        let text = if text.contains('\0') {
            text.replace('\0', " ")
        } else {
            text
        };
        lines.push(Said {
            of: line.of,
            source: Ref::from(&line.source),
            session: stretch.session.clone(),
            place: *place,
            speaker,
            person,
            other,
            at: past_time(epoch, line.at),
            utc_offset_min: line.utc_offset_min,
            text,
        });
        *place = place
            .checked_add(1)
            .ok_or_else(|| WorkerError("session too long".into()))?;
    }
    Ok(lines)
}

/// What a tool was asked to do, for the one line that an extraction shows of it.
fn act(line: &psys_outlets::past::Line) -> Option<(Ref, String)> {
    let What::Did { args, .. } = &line.what else {
        return None;
    };
    let args = serde_json::from_str::<serde_json::Value>(&args.0).ok()?;
    let value = |value: &serde_json::Value| match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        _ => None,
    };
    let asked: Vec<_> = match &args["command"] {
        serde_json::Value::String(command) => vec![command.clone()],
        _ => args.as_object()?.values().filter_map(value).collect(),
    };
    Some((Ref::from(&line.source), asked.join(" · ")))
}

/// Whether every program of a shell command only prints what is stored, as in
/// `cd app && rg -n "a|b" src | head`. Any other program, and one that writes
/// to a file, may have done something worth remembering, so doubt keeps the
/// result.
fn only_looks(args: &str) -> bool {
    const PROGRAMS: [&str; 23] = [
        "bat", "cat", "cd", "cut", "du", "fd", "file", "find", "grep", "egrep", "fgrep", "head",
        "less", "ls", "pwd", "rg", "sed", "sort", "stat", "tail", "tree", "uniq", "wc",
    ];
    /// With these, `find` and `fd` act on what they find.
    const ACTS: [&str; 13] = [
        "-delete",
        "-exec",
        "-execdir",
        "-fls",
        "-fprint",
        "-fprint0",
        "-fprintf",
        "-ok",
        "-okdir",
        "-x",
        "-X",
        "--exec",
        "--exec-batch",
    ];
    let args = serde_json::from_str::<serde_json::Value>(args).ok();
    let Some(command) = args.as_ref().and_then(|args| args["command"].as_str()) else {
        return false;
    };
    // A command inside another one could do anything.
    if command.contains('`') || command.contains("$(") || command.contains("<(") {
        return false;
    }
    let mut programs = vec![String::new()];
    let mut quote = None;
    for c in command.chars() {
        let last = programs.last_mut().expect("one program at least");
        match (quote, c) {
            (Some(open), _) if open == c => quote = None,
            // Keep quoted words out of the way of the separators.
            (Some(_), _) => last.push('_'),
            (None, '"' | '\'') => quote = Some(c),
            (None, '|' | ';' | '&' | '\n') => programs.push(String::new()),
            (None, '>') => last.push_str(" > "),
            (None, _) => last.push(c),
        }
    }
    let mut looked = false;
    for program in &programs {
        let mut words = Vec::new();
        let mut writes = false;
        for word in program.split_whitespace() {
            if word == ">" {
                writes = true;
            } else if !std::mem::take(&mut writes) {
                words.push(word);
            } else if word != "/dev/null" {
                return false;
            }
        }
        // `2>&1` leaves a bare number behind.
        let Some((&name, words)) = words.split_first().filter(|(word, _)| **word != "1") else {
            continue;
        };
        let short = |word: &str, flag| {
            word.strip_prefix('-')
                .is_some_and(|flags| !flags.starts_with('-') && flags.contains(flag))
        };
        let acts = match name {
            "find" | "fd" => words.iter().any(|word| ACTS.contains(word)),
            "sed" => (words.iter()).any(|w| w.starts_with("-i") || w.starts_with("--in-place")),
            "sort" | "tree" => (words.iter()).any(|w| short(w, 'o') || w.starts_with("--output")),
            // The second file is the one it writes.
            "uniq" => words.iter().filter(|word| !word.starts_with('-')).count() > 1,
            _ => false,
        };
        if acts || !PROGRAMS.contains(&name) {
            return false;
        }
        looked |= !matches!(name, "cd" | "pwd");
    }
    looked
}

impl Engine {
    pub(super) async fn journal(
        &self,
        owner: &Owner,
        ended: &[(SourceRef, psys_outlets::At)],
        known: &HashMap<SourceRef, Position>,
        cancel: &Cancel,
        mut fresh: Option<&mut Fresh>,
    ) -> Result<(Vec<Talk>, HashMap<SourceRef, Position>), WorkerError> {
        let mut positions = HashMap::with_capacity(ended.len());
        let mut places = HashMap::<String, u64>::new();
        let mut talks = Vec::new();
        let person_label = self.person_label(owner);
        // One read of the past serves every stretch this pass needs.
        let mut read = HashMap::<SourceRef, GroupedStretch>::new();
        let mut shifted = 0;
        // Past gives end order. A late insertion can move the positions of
        // later stretches of that session, but never of another session.
        for (i, (source, at)) in ended.iter().cloned().enumerate() {
            running(cancel)?;
            if let Some(old) = known.get(&source)
                && places.get(&old.session).copied().unwrap_or_default() == old.start
            {
                places.insert(old.session.clone(), old.end);
                positions.insert(source, old.clone());
                continue;
            }
            if !read.contains_key(&source) {
                // A shifted session is read again as a whole. A withdrawal can
                // shift many, so from the second one on read all that is left.
                let session = known.get(&source).map(|p| &p.session);
                shifted += usize::from(session.is_some());
                let wanted: Vec<_> = ended[i..]
                    .iter()
                    .map(|(s, _)| s)
                    .filter(|s| {
                        *s == &source
                            || !read.contains_key(s)
                                && (shifted > 1
                                    || known.get(s).is_none_or(|p| Some(&p.session) == session))
                    })
                    .cloned()
                    .collect();
                let found = self
                    .past
                    .grouped_stretches(owner, &wanted)
                    .await
                    .map_err(unsure)?;
                read.extend(found.into_iter().map(|s| (s.stretch.source.clone(), s)));
            }
            let Some(GroupedStretch { stretch, groups }) = read.remove(&source) else {
                continue;
            };
            let session = stretch.session.clone();
            let place = places.entry(session.clone()).or_default();
            let start = *place;
            if !groups.is_empty() && groups.len() != stretch.lines.len() {
                return Err(WorkerError("incomplete line grouping".into()));
            }
            let groups = if fresh.is_none() && !groups.is_empty() {
                (start..)
                    .zip(
                        stretch
                            .lines
                            .iter()
                            .zip(groups)
                            .filter(|(line, _)| !matches!(line.what, What::Noted { .. }))
                            .enumerate()
                            .map(|(index, (_, group))| (group, index)),
                    )
                    .collect()
            } else {
                HashMap::new()
            };
            let acts = match &fresh {
                Some(_) => Acts::new(),
                None => stretch.lines.iter().filter_map(act).collect(),
            };
            let lines = convert(owner, person_label, self.past_epoch, stretch, place)?;
            positions.insert(
                source.clone(),
                Position {
                    session,
                    start,
                    end: *place,
                    lines: lines.iter().map(|l| l.source.clone()).collect(),
                },
            );
            if let Some(new) = fresh.as_deref_mut() {
                for line in lines {
                    new.page.push(line);
                    if new.page.len() == PAGE {
                        running(cancel)?;
                        new.flush(self, owner).await?;
                    }
                }
            } else {
                talks.push(Talk {
                    groups,
                    source,
                    at: past_time(self.past_epoch, at),
                    lines,
                    acts,
                });
            }
        }
        if let Some(new) = fresh {
            new.flush(self, owner).await?;
            // Replay counts only surviving lines. Indexed positions still have
            // gaps after a withdrawal, so append beyond every surviving page.
            new.next_place
                .retain(|session, _| places.contains_key(session));
            for (line, _) in &mut new.lines {
                let next = new.next_place.entry(line.session.clone()).or_default();
                line.place = line.place.max(*next);
                *next = line
                    .place
                    .checked_add(1)
                    .ok_or_else(|| WorkerError("session too long".into()))?;
            }
        }
        Ok((talks, positions))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::{At, Json, outlets::How, past::Line};

    #[test]
    fn notes_are_not_evidence_and_actions_keep_the_result_verbatim() {
        let owner = Owner::new("p", "Vexa", "A").unwrap();
        let line = |id: &str, what| Line {
            of: None,
            utc_offset_min: None,
            source: SourceRef {
                id: id.into(),
                revision: 2,
            },
            at: At(42),
            what,
        };
        let mut stretch = Stretch {
            source: SourceRef {
                id: "run".into(),
                revision: 3,
            },
            session: "session".into(),
            lines: vec![
                line(
                    "1",
                    What::Said {
                        by: By::Other("민".into()),
                        text: "확인해 줘".into(),
                    },
                ),
                line(
                    "2",
                    What::Noted {
                        plug: "memory".into(),
                        text: "injected".into(),
                        from: vec![],
                    },
                ),
                line(
                    "3",
                    What::Did {
                        tool: "read".into(),
                        args: Json("{}".into()),
                        how: How::Failed,
                        text: " 없음\n".into(),
                    },
                ),
            ],
        };
        let origin = psys_outlets::past::Of::Relay(stretch.source.clone());
        stretch.lines[0].of = Some(origin.clone());
        stretch.lines[0].utc_offset_min = Some(345);
        let mut place = 5;
        let lines = convert(&owner, owner.person(), Moment(0), stretch, &mut place).unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].of, Some(origin));
        assert_eq!(lines[1].of, None);
        assert_eq!(lines[0].utc_offset_min, Some(345));
        assert_eq!(lines[1].utc_offset_min, None);
        assert_eq!(lines[0].speaker, "민");
        assert_eq!(lines[1].text, " 없음\n");
        assert_eq!(lines[1].source.revision, 2);
        assert_eq!((lines[0].place, lines[1].place, place), (5, 6, 7));
    }

    /// `git ls-files -z` separates names with NUL, which PostgreSQL cannot keep.
    #[test]
    fn a_nul_in_an_output_becomes_a_space_and_moves_no_quote() {
        let owner = Owner::new("p", "Vexa", "A").unwrap();
        let source = |id: &str| SourceRef {
            id: id.into(),
            revision: 1,
        };
        let text = "src/main.rs\0기록.md\0";
        let line = Line {
            of: None,
            utc_offset_min: None,
            source: source("line"),
            at: At(42),
            what: What::Did {
                tool: "shell".into(),
                args: Json(r#"{"command":"git ls-files -z"}"#.into()),
                how: How::Done,
                text: text.into(),
            },
        };
        let stretch = Stretch {
            source: source("run"),
            session: "session".into(),
            lines: vec![line],
        };
        let rows = convert(&owner, owner.person(), Moment(0), stretch, &mut 0).unwrap();
        assert_eq!(rows[0].text, "src/main.rs 기록.md ");
        assert_eq!(rows[0].text.find("기록"), text.find("기록"));
    }

    #[test]
    fn a_shell_command_is_a_lookup_only_if_every_program_just_prints() {
        for (command, looked) in [
            ("grep -rn 'a|b && c' src", true),
            (
                "cd app && rg -n \"fn (a|b)\" . 2>/dev/null | head -50",
                true,
            ),
            ("find . -name '*.rs' 2>&1 | wc -l", true),
            ("cat Cargo.toml; ls -la\nsed -n '1,80p' src/lib.rs", true),
            ("find . -name '*.tmp' -delete", false),
            ("sed -i s/a/b/ src/lib.rs", false),
            ("grep -rl old src | xargs sed s/old/new/", false),
            ("cargo test && cat report.txt", false),
            ("rg TODO src &> /dev/null; ls >/dev/null 2>&1", true),
            ("rg 'a -> b' src | sort -u | uniq -c", true),
            ("cat a.md b.md > all.md", false),
            ("cat notes.md >>\"$OUT\"", false),
            ("cat <<EOF > plan.md\ncd\nEOF", false),
            ("sort -uo names.txt names.txt", false),
            ("sort --output=names.txt names.txt", false),
            ("uniq names.txt unique.txt", false),
            ("find . -name '*.rs' -fprint files.txt", false),
            ("cat $(make report)", false),
            ("cd app", false),
            ("", false),
        ] {
            let args = serde_json::json!({ "command": command }).to_string();
            assert_eq!(only_looks(&args), looked, "{command}");
        }
        assert!(!only_looks("not json"));
    }

    #[test]
    fn only_the_owners_own_words_count_as_the_persons() {
        let owner = Owner::new("p", "Vexa", "A").unwrap();
        let text = "Please use footnotes in future replies.";
        let said = |by| What::Said {
            by,
            text: text.into(),
        };
        for (what, person, other) in [
            (said(By::Person), true, false),
            (said(By::Agent), false, false),
            (said(By::Other("Mina".into())), false, true),
            // A label confers no role, even when it is a name of the owner or the agent.
            (said(By::Other("Vexa".into())), false, true),
            (said(By::Other("A".into())), false, true),
            (
                What::Did {
                    tool: "read".into(),
                    args: Json("{}".into()),
                    how: How::Done,
                    text: text.into(),
                },
                false,
                false,
            ),
        ] {
            let source = |id: &str| SourceRef {
                id: id.into(),
                revision: 1,
            };
            let stretch = Stretch {
                source: source("run"),
                session: "session".into(),
                lines: vec![Line {
                    of: None,
                    utc_offset_min: None,
                    source: source("line"),
                    at: At(42),
                    what: what.clone(),
                }],
            };
            let rows = convert(&owner, owner.person(), Moment(0), stretch, &mut 0).unwrap();
            assert_eq!((rows[0].person, rows[0].other), (person, other), "{what:?}");
            let agent = what == said(By::Agent);
            assert_eq!(rows[0].by_agent(owner.agent()), agent, "{what:?}");
            assert_eq!(rows[0].text, text);
        }
    }
}
