// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Read-only CLI views of sessions and recorded model usage.
use crate::{cli::valid_session, protocol::Event};
use std::io::{self, Write};

#[derive(Debug)]
pub struct Row {
    pub id: String,
    pub title: Option<String>,
    pub started: u64,
    pub last: u64,
    pub end: String,
    pub damaged: bool,
}

impl Row {
    fn unusable(&self) -> bool {
        self.damaged || !valid_session(&self.id)
    }
}

fn ordered(rows: &[Row]) -> Vec<&Row> {
    let mut view: Vec<_> = rows.iter().collect();
    view.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.id.cmp(&b.id)));
    view
}

/// Keep even unreadable entries visible, with one physical line per session.
pub fn sessions(out: &mut impl Write, rows: &[Row]) -> io::Result<()> {
    writeln!(out, "#\tID\tNAME\tSTARTED\tLAST\tEND")?;
    for (index, row) in ordered(rows).into_iter().enumerate() {
        let end = if row.unusable() { "damaged" } else { &row.end };
        writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}",
            index + 1,
            row.id.escape_debug(),
            row.title.as_deref().unwrap_or_default().escape_debug(),
            row.started,
            row.last,
            end.escape_debug(),
        )?;
    }
    out.flush()
}

/// None selects the most recent activity. A tied timestamp needs an explicit
/// choice, even if only one of the sessions can be opened.
pub fn resolve<'a>(rows: &'a [Row], selector: Option<&str>) -> Result<&'a str, &'static str> {
    let view = ordered(rows);
    let latest = view.first().ok_or("no sessions found")?.last;
    let number = selector
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<usize>().ok());
    let mut matches = view
        .into_iter()
        .enumerate()
        .filter(|(index, row)| match selector {
            None => row.last == latest,
            Some(s) => row.id == s || row.title.as_deref() == Some(s) || number == Some(index + 1),
        });
    let (_, row) = matches.next().ok_or("session not found")?;
    if matches.next().is_some() {
        return Err("ambiguous session selector");
    }
    if row.unusable() {
        return Err("session is damaged");
    }
    Ok(&row.id)
}

/// Preserve receipt order, including repeated attempts at the same request.
pub fn cache(out: &mut impl Write, events: impl IntoIterator<Item = Event>) -> io::Result<()> {
    report(events, |event| event.send(out))
}

pub fn table(out: &mut impl Write, events: impl IntoIterator<Item = Event>) -> io::Result<()> {
    writeln!(out, "REQUEST\tTRY\tPLAIN\tREAD\tWRITTEN\tOUTPUT\tMISS")?;
    report(events, |event| {
        if let Event::Usage {
            request,
            attempt,
            plain,
            read,
            written,
            output,
            miss,
            ..
        } = event
        {
            let n = |value: Option<u64>| value.map_or_else(|| "?".into(), |v| v.to_string());
            let reason = match miss {
                Some(m) => serde_json::to_string(&m).map_err(io::Error::other)?,
                None => "-".into(),
            };
            writeln!(
                out,
                "{request}\t{attempt}\t{}\t{}\t{}\t{}\t{}",
                n(plain),
                n(read),
                n(written),
                n(output),
                reason.trim_matches('"')
            )?;
        }
        Ok(())
    })
}

fn report(
    events: impl IntoIterator<Item = Event>,
    mut print: impl FnMut(Event) -> io::Result<()>,
) -> io::Result<()> {
    for event in events {
        let Event::Usage { .. } = &event else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected a usage event",
            ));
        };
        print(event)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, title: Option<&str>, last: u64) -> Row {
        Row {
            id: id.into(),
            title: title.map(String::from),
            started: 1,
            last,
            end: "done".into(),
            damaged: false,
        }
    }

    #[test]
    fn numbers_follow_the_display_and_names_are_exact() {
        let rows = [row("a", None, 2), row("b", Some("My work"), 3)];
        let mut out = Vec::new();
        sessions(&mut out, &rows).unwrap();
        assert_eq!(
            out,
            b"#\tID\tNAME\tSTARTED\tLAST\tEND\n1\tb\tMy work\t1\t3\tdone\n2\ta\t\t1\t2\tdone\n"
        );
        for selector in [None, Some("1"), Some("01"), Some("b"), Some("My work")] {
            assert_eq!(resolve(&rows, selector), Ok("b"));
        }
        assert_eq!(resolve(&rows, Some("2")), Ok("a"));
        for selector in ["0", "3", "My", "my work", "+1"] {
            assert!(resolve(&rows, Some(selector)).is_err());
        }
        assert!(resolve(&[], None).is_err());
    }

    #[test]
    fn collisions_across_rows_require_a_choice() {
        let rows = [
            row("a", Some("dup"), 3),
            row("2", Some("dup"), 3),
            row("c", Some("a"), 2),
        ];
        for selector in [None, Some("dup"), Some("a"), Some("2")] {
            assert_eq!(resolve(&rows, selector), Err("ambiguous session selector"));
        }
        assert_eq!(resolve(&[row("1", Some("1"), 3)], Some("1")), Ok("1"));
    }

    #[test]
    fn damage_is_visible_and_never_silently_skipped() {
        let mut rows = [
            row("old", None, 2),
            row("bad", Some("broken"), 4),
            row("../x\n", Some("x\t\u{1b}"), 3),
        ];
        rows[1].damaged = true;
        rows[0].end = "done\r".into();
        let mut out = Vec::new();
        sessions(&mut out, &rows).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.lines().count(), 4);
        assert!(text.contains("1\tbad\tbroken\t1\t4\tdamaged\n"));
        assert!(text.contains("2\t../x\\n\tx\\t\\u{1b}\t1\t3\tdamaged\n"));
        assert!(text.ends_with("done\\r\n"));
        for selector in [None, Some("1"), Some("bad"), Some("broken"), Some("2")] {
            assert_eq!(resolve(&rows, selector), Err("session is damaged"));
        }
        assert_eq!(resolve(&rows, Some("3")), Ok("old"));
    }

    fn usage(attempt: u64, miss: Option<&str>) -> Event {
        Event::Usage {
            seq: attempt,
            run: "r".into(),
            request: 1,
            attempt,
            model: "example".into(),
            used: None,
            format: "openai-responses".into(),
            account: None,
            sent: 100 * attempt,
            first_piece: None,
            ended: 100 * attempt + 50,
            front_length: 100,
            fingerprint: "abc".into(),
            reset: None,
            plain: None,
            read: Some(if miss.is_some() { 0 } else { 12 }),
            written: Some(12),
            output: None,
            miss: miss.map(String::from),
        }
    }

    #[test]
    fn expiration_requires_more_than_an_hour() {
        use psyche_model::{
            usage::{Attempt, receipt},
            wire,
        };
        use psyche_types::{
            Affinity, At, Block, ConversationItem, Entry, Format, Instructions, Item, Lane,
            Request, Role, RunId, Usage,
        };
        let request = Request {
            model: "example".into(),
            thinking: None,
            effort: "low".into(),
            max_output: 64,
            lane: Lane("test".into()),
            affinity: Affinity::Lane(Lane("test".into())),
            tools: vec![],
            instructions: Instructions::default(),
            shape: None,
            messages: vec![ConversationItem {
                role: Role::User,
                blocks: vec![Block::Text("go".into())],
            }],
        };
        let wire = wire::wire(&request, Format::Responses, "test").unwrap();
        let attempt = |n, sent, first, ended| Attempt {
            request: 1,
            attempt: n,
            model: &request.model,
            format: Format::Responses,
            sent_ms: sent,
            first_piece_ms: first,
            ended_ms: ended,
            reset: None,
        };
        let counts = Usage {
            input: Some(2048),
            cache_read: Some(0),
            ..Usage::default()
        };
        let first = receipt(attempt(1, 50, None, 100), &wire, counts.clone(), None);
        let project = |seq, row| {
            crate::protocol::usage(&Item {
                seq,
                revision: 1,
                at: At(0),
                run: RunId(1),
                event: Entry::Used(Box::new(row)),
            })
            .unwrap()
        };
        for gap in [300_001, 3_600_000, 3_600_001] {
            let next = receipt(
                attempt(2, 100 + gap, Some(110 + gap), 120 + gap),
                &wire,
                counts.clone(),
                Some((&wire, &first)),
            );
            let mut bytes = Vec::new();
            cache(&mut bytes, [project(1, first.clone()), project(2, next)]).unwrap();
            let rows: Vec<serde_json::Value> = String::from_utf8(bytes)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(rows[0].get("first_ms"), Some(&serde_json::Value::Null));
            assert_eq!(rows[1]["sent_ms"], 100 + gap);
            assert_eq!(rows[1]["first_ms"], 110 + gap);
            assert_eq!(rows[1]["ended_ms"], 120 + gap);
            assert_eq!(
                rows[1]["front"],
                base16ct::lower::encode_string(&first.front)
            );
            assert_eq!(
                rows[1]["miss"],
                if gap > 3_600_000 {
                    "expired"
                } else {
                    "unknown"
                }
            );
        }
    }

    #[test]
    fn jsonl_keeps_recorded_miss_strings_without_reclassification() {
        let mut bytes = Vec::new();
        let reasons = ["prefix_changed", "compaction", "expired", "provider_reason"];
        cache(
            &mut bytes,
            reasons
                .iter()
                .enumerate()
                .map(|(n, reason)| usage(n as u64 + 1, Some(reason))),
        )
        .unwrap();
        let rows: Vec<_> = bytes
            .split_inclusive(|b| *b == b'\n')
            .map(|line| serde_json::from_slice::<serde_json::Value>(line).unwrap())
            .collect();
        assert_eq!(rows.len(), reasons.len());
        for (row, reason) in rows.iter().zip(reasons) {
            assert_eq!(row["miss"], reason);
        }
    }

    #[test]
    fn cache_keeps_each_attempt_and_stops_before_non_usage_data() {
        let mut out = Vec::new();
        cache(&mut out, []).unwrap();
        assert!(out.is_empty());
        let events = [
            usage(1, Some("first")),
            usage(2, None),
            Event::Text {
                run: "r".into(),
                text: "private".into(),
            },
            usage(3, None),
        ];
        let error = cache(&mut out, events).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(out.ends_with(b"\n"));
        let decoded = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Event>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(decoded, [usage(1, Some("first")), usage(2, None)]);
    }
}
