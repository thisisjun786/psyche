// SPDX-License-Identifier: AGPL-3.0-only
//! Read-only CLI views of sessions and recorded model usage.
use crate::{cli::valid_session, protocol::Event};
use psys_outlets::capability::Lane;
use psys_outlets::receipt::{LaneReceipt, Saving, SavingReceipt};
use psys_types::{At, Receipt, Reset, RunId};
use std::{
    collections::BTreeMap,
    io::{self, Write},
    path::Path,
};

#[derive(Debug)]
pub struct Row {
    pub id: String,
    pub title: Option<String>,
    /// Where it was opened.
    pub folder: Option<String>,
    /// The first line the person wrote. `None` before that.
    pub about: Option<String>,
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

pub(crate) fn ordered(rows: &[Row]) -> Vec<&Row> {
    let mut view: Vec<_> = rows.iter().collect();
    view.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.id.cmp(&b.id)));
    view
}

/// The most letters of a first message, and of a folder, in the table.
const WIDE: usize = 48;

fn when(ms: u64) -> String {
    let known = Some(At(ms)).filter(|at| at.0 > 0);
    known
        .and_then(psys_session_journal::local_time)
        .unwrap_or_else(|| "-".into())
}

/// The name, or else how the conversation began. The quotes say that it is no name.
fn title(row: &Row) -> String {
    match (&row.title, &row.about) {
        (Some(title), _) => title.escape_debug().to_string(),
        (None, Some(about)) => match about.char_indices().nth(WIDE) {
            Some((end, _)) => format!("\"{}...\"", about[..end].trim_end().escape_debug()),
            None => format!("\"{}\"", about.escape_debug()),
        },
        (None, None) => "-".into(),
    }
}

/// The end of the path, which tells folders apart. `home` is written as `~`.
fn place(folder: Option<&str>, home: Option<&Path>) -> String {
    let Some(folder) = folder else {
        return "-".into();
    };
    let inside = home.and_then(|home| Path::new(folder).strip_prefix(home).ok());
    let whole = match inside {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => folder.into(),
    };
    let extra = whole.chars().count().saturating_sub(WIDE);
    let Some((start, _)) = whole.char_indices().nth(extra).filter(|_| extra > 0) else {
        return whole.escape_debug().to_string();
    };
    let kept = &whole[start..];
    let kept = kept.find('/').map_or(kept, |slash| &kept[slash..]);
    format!("...{}", kept.escape_debug())
}

/// Keep even unreadable entries visible, with one physical line per session.
pub fn sessions(out: &mut impl Write, rows: &[Row]) -> io::Result<()> {
    writeln!(out, "#\tID\tTITLE\tSTARTED\tLAST\tEND\tFOLDER")?;
    let home = std::env::home_dir();
    for (index, row) in ordered(rows).into_iter().enumerate() {
        let end = if row.unusable() { "damaged" } else { &row.end };
        writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            index + 1,
            row.id.escape_debug(),
            title(row),
            when(row.started),
            when(row.last),
            end.escape_debug(),
            place(row.folder.as_deref(), home.as_deref()),
        )?;
    }
    out.flush()
}

/// One JSON object per session, for programs that show a choice.
pub fn sessions_jsonl(out: &mut impl Write, rows: &[Row]) -> io::Result<()> {
    for (index, row) in ordered(rows).into_iter().enumerate() {
        let line = serde_json::json!({
            "number": index + 1, "id": row.id, "name": row.title,
            "about": row.about, "folder": row.folder,
            "started_ms": row.started, "last_ms": row.last,
            "end": Some(&row.end).filter(|end| !end.is_empty()),
            "damaged": row.unusable(),
        });
        serde_json::to_writer(&mut *out, &line).map_err(io::Error::other)?;
        writeln!(out)?;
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
    report(events, |event| {
        let mut row = serde_json::to_value(event).map_err(io::Error::other)?;
        row["engine"] = serde_json::Value::Null;
        serde_json::to_writer(&mut *out, &row).map_err(io::Error::other)?;
        writeln!(out)?;
        out.flush()
    })
}

/// Sequence and run are available together only when reading a journal entry.
pub type CacheReceipt = (Option<(u64, RunId)>, Receipt);

pub struct ChildUsage {
    pub parent: String,
    pub session: String,
    pub receipts: Vec<CacheReceipt>,
}

/// Keep journal positions when the backend supplies them.
pub(crate) fn conversation(
    out: &mut impl Write,
    session: &str,
    receipts: &[CacheReceipt],
) -> io::Result<()> {
    session_rows(out, session, None, receipts)
}

fn session_rows(
    out: &mut impl Write,
    session: &str,
    parent: Option<&str>,
    receipts: &[CacheReceipt],
) -> io::Result<()> {
    for (position, receipt) in receipts {
        let (seq, run) = position.map(|(seq, run)| (seq, run.0.to_string())).unzip();
        let mut row = usage_row(receipt);
        row["session"] = session.into();
        if let Some(parent) = parent {
            row["parent"] = parent.into();
        }
        row["seq"] = seq.into();
        row["run"] = run.into();
        serde_json::to_writer(&mut *out, &row).map_err(io::Error::other)?;
        writeln!(out)?;
    }
    Ok(())
}

pub(crate) fn children(
    out: &mut impl Write,
    children: &[ChildUsage],
    jsonl: bool,
    total: &mut Summary,
) -> io::Result<()> {
    if children.is_empty() {
        return Ok(());
    }
    let mut summary = Summary::default();
    if !jsonl {
        write!(out, "PARENT\tCHILD\t")?;
        table_header(out, false)?;
    }
    for child in children {
        if jsonl {
            session_rows(out, &child.session, Some(&child.parent), &child.receipts)?;
        } else {
            for (_, receipt) in &child.receipts {
                write!(
                    out,
                    "{}\t{}\t",
                    child.parent.escape_debug(),
                    child.session.escape_debug()
                )?;
                summary.row(out, receipt)?;
            }
        }
    }
    if !jsonl {
        summary.write(out, "children")?;
        total.include(summary);
    }
    Ok(())
}

fn usage_row(receipt: &Receipt) -> serde_json::Value {
    let reset = receipt.reset.map(|reason| match reason {
        Reset::Shortened => "shortened",
        Reset::ModelChanged => "model_changed",
        Reset::Withdrawn => "withdrawn",
    });
    let mut row = serde_json::json!({
        "type": "usage", "engine": null, "session": null, "seq": null, "run": null,
        "request": receipt.request, "attempt": receipt.attempt, "rejected": receipt.rejected,
        "model": receipt.model, "used": receipt.actual_model,
        "format": receipt.format.name(), "account": receipt.account,
        "sent_ms": receipt.sent_ms, "first_ms": receipt.first_piece_ms,
        "ended_ms": receipt.ended_ms, "front_length": receipt.front_len,
        "front": base16ct::lower::encode_string(&receipt.front), "reset": reset,
        "plain": receipt.plain, "read": receipt.read, "written": receipt.written,
        "output": receipt.output, "miss": receipt.miss_reason,
        "cost_usd": receipt.cost_usd,
    });
    // Only an HTTP error reply has these.
    if let Some(status) = receipt.http_status {
        row["http_status"] = status.into();
    }
    if let Some(wait) = receipt.retry_after_ms {
        row["retry_after_ms"] = wait.into();
    }
    row
}

pub(crate) fn engines(
    out: &mut impl Write,
    attempts: &[psys_runtime::drive::receipts::Attempt],
    jsonl: bool,
    total: &mut Summary,
) -> io::Result<()> {
    if attempts.is_empty() {
        return Ok(());
    }
    let mut summary = Summary::default();
    if !jsonl {
        write!(out, "ENGINE\t")?;
        table_header(out, false)?;
    }
    for attempt in attempts {
        let engine = match attempt.engine.as_str() {
            // Scripts read this one.
            "world" if jsonl => "cradle",
            "world" => "clotho",
            name => name,
        };
        if jsonl {
            let mut row = usage_row(&attempt.receipt);
            row["engine"] = engine.into();
            row["step"] = attempt.step.as_str().into();
            row["fence"] = attempt.fence.into();
            row["claim_attempt"] = attempt.attempt.into();
            serde_json::to_writer(&mut *out, &row).map_err(io::Error::other)?;
            writeln!(out)?;
        } else {
            write!(out, "{}\t", engine.escape_debug())?;
            summary.row(out, &attempt.receipt)?;
        }
    }
    if !jsonl {
        summary.write(out, "engines")?;
        total.include(summary);
    }
    Ok(())
}

/// Sends to embedding and scoring services. Their tokens are of other models
/// and prices, so no total of the conversation includes them.
pub(crate) fn lanes(out: &mut impl Write, sends: &[LaneReceipt], jsonl: bool) -> io::Result<()> {
    if sends.is_empty() {
        return Ok(());
    }
    if !jsonl {
        writeln!(out, "SERVICE\tLANE\tMODEL\tINPUT\tCOST_USD\tOUTCOME")?;
    }
    for send in sends {
        let mut row = serde_json::to_value(send).map_err(io::Error::other)?;
        if jsonl {
            row["type"] = "lane_usage".into();
            serde_json::to_writer(&mut *out, &row).map_err(io::Error::other)?;
            writeln!(out)?;
            continue;
        }
        let model = send
            .resolved_model
            .as_ref()
            .unwrap_or(&send.requested_model);
        let input = send.input_tokens.map(|count| count.to_string());
        // A search has no tokens to miss.
        let none = if send.lane == Lane::Search { "-" } else { "?" };
        writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}",
            send.account.escape_debug(),
            send.lane.name(),
            model.escape_debug(),
            input.as_deref().unwrap_or(none),
            send.cost_usd.as_deref().unwrap_or("?").escape_debug(),
            row["outcome"].as_str().unwrap_or("?"),
        )?;
    }
    if !jsonl {
        let known: Vec<_> = sends.iter().filter_map(|send| send.input_tokens).collect();
        let input: u128 = known.iter().map(|count| u128::from(*count)).sum();
        // Like the other sums, a partial one says what the services did report.
        let counted = sends.iter().filter(|send| send.lane != Lane::Search);
        let partial = if known.len() < counted.count() {
            "+?"
        } else {
            ""
        };
        writeln!(
            out,
            "services\tsent={}\tinput={input}{partial}",
            sends.len()
        )?;
    }
    Ok(())
}

/// What shortening tool results spared, summed up for each tool. The control
/// group was shown whole, so its row says what would have been spared.
pub(crate) fn savings(
    out: &mut impl Write,
    savings: &[SavingReceipt],
    jsonl: bool,
) -> io::Result<()> {
    if jsonl {
        for saving in savings {
            let mut row = serde_json::to_value(saving).map_err(io::Error::other)?;
            row["type"] = "saving".into();
            serde_json::to_writer(&mut *out, &row).map_err(io::Error::other)?;
            writeln!(out)?;
        }
        return Ok(());
    }
    if savings.is_empty() {
        return Ok(());
    }
    let mut tools = BTreeMap::<(bool, &str), [u64; 4]>::new();
    let (mut reads, mut refused) = ([0_u64; 2], 0_u64);
    for saving in savings {
        match &saving.saving {
            Saving::Fold(fold) => {
                let sums = tools.entry((fold.control, &fold.tool)).or_default();
                let more = [
                    1,
                    fold.before_tokens,
                    fold.after_tokens,
                    fold.repeated_bytes,
                ];
                for (sum, more) in sums.iter_mut().zip(more) {
                    *sum = sum.saturating_add(more);
                }
            }
            Saving::LookBack { bytes } => {
                reads = [reads[0] + 1, reads[1].saturating_add(*bytes)];
            }
            Saving::Refused { .. } => refused += 1,
        }
    }
    writeln!(
        out,
        "SHORTENED\tGROUP\tRESULTS\tTOKENS_BEFORE\tTOKENS_AFTER\tREPEATED_BYTES"
    )?;
    for ((control, tool), [results, before, after, repeated]) in tools {
        let group = if control { "control" } else { "shortened" };
        writeln!(
            out,
            "{}\t{group}\t{results}\t{before}\t{after}\t{repeated}",
            tool.escape_debug()
        )?;
    }
    let [reads, bytes] = reads;
    writeln!(
        out,
        "read again\tresults={reads}\tbytes={bytes}\trefusals={refused}"
    )
}

pub(crate) fn table_header(out: &mut impl Write, all: bool) -> io::Result<()> {
    if all {
        write!(out, "SESSION\t")?;
    }
    writeln!(
        out,
        "REQUEST\tTRY\tPLAIN\tREAD\tWRITTEN\tOUTPUT\tMISS\tREJECTED"
    )
}

#[derive(Default)]
struct Tokens {
    sum: u128,
    known: usize,
}

/// One accumulator per source, shared across sessions and retries.
#[derive(Default)]
pub(crate) struct Summary {
    accepted: usize,
    rejected: usize,
    misses: usize,
    tokens: [Tokens; 4],
}

impl Summary {
    fn include(&mut self, other: Self) {
        self.accepted += other.accepted;
        self.rejected += other.rejected;
        self.misses += other.misses;
        for (total, part) in self.tokens.iter_mut().zip(other.tokens) {
            total.sum += part.sum;
            total.known += part.known;
        }
    }

    pub(crate) fn row(&mut self, out: &mut impl Write, receipt: &Receipt) -> io::Result<()> {
        write!(out, "{}\t{}", receipt.request, receipt.attempt)?;
        self.measurements(
            out,
            [receipt.plain, receipt.read, receipt.written, receipt.output],
            receipt.miss_reason.as_deref(),
            receipt.rejected,
        )
    }

    fn measurements(
        &mut self,
        out: &mut impl Write,
        counts: [Option<u64>; 4],
        miss: Option<&str>,
        rejected: bool,
    ) -> io::Result<()> {
        if rejected {
            self.rejected += 1;
        } else {
            self.accepted += 1;
            self.misses += usize::from(miss.is_some());
        }
        for (total, count) in self.tokens.iter_mut().zip(counts) {
            if let Some(value) = count {
                write!(out, "\t{value}")?;
                if !rejected {
                    total.sum += u128::from(value);
                    total.known += 1;
                }
            } else {
                write!(out, "\t?")?;
            }
        }
        let reason = serde_json::to_string(miss.unwrap_or("-")).map_err(io::Error::other)?;
        writeln!(out, "\t{}\t{rejected}", &reason[1..reason.len() - 1])
    }

    pub(crate) fn write(&self, out: &mut impl Write, source: &str) -> io::Result<()> {
        write!(out, "{}\taccepted={}", source.escape_debug(), self.accepted)?;
        for (name, total) in ["plain", "read", "written", "output"]
            .into_iter()
            .zip(&self.tokens)
        {
            write!(out, "\t{name}=")?;
            // A partial sum still reports the tokens the provider did disclose.
            if total.known == self.accepted {
                write!(out, "{}", total.sum)?;
            } else if total.known == 0 {
                write!(out, "?")?;
            } else {
                write!(out, "{}+?", total.sum)?;
            }
        }
        writeln!(out, "\tmisses={}\trejected={}", self.misses, self.rejected)
    }
}

pub fn table(out: &mut impl Write, events: impl IntoIterator<Item = Event>) -> io::Result<()> {
    table_header(out, false)?;
    let mut summary = Summary::default();
    report(events, |event| {
        if let Event::Usage {
            rejected,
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
            write!(out, "{request}\t{attempt}")?;
            summary.measurements(
                out,
                [plain, read, written, output],
                miss.as_deref(),
                rejected,
            )?;
        }
        Ok(())
    })?;
    summary.write(out, "conversation")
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
            folder: None,
            about: None,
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
            String::from_utf8(out).unwrap(),
            format!(
                "#\tID\tTITLE\tSTARTED\tLAST\tEND\tFOLDER\n\
                 1\tb\tMy work\t{0}\t{0}\tdone\t-\n2\ta\t-\t{0}\t{0}\tdone\t-\n",
                when(1)
            )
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
    fn a_row_tells_a_person_when_what_and_where() {
        // No epoch number, and no invented time where none is known.
        let shown = when(1_893_488_400_000);
        assert!(shown.starts_with("20") && shown.contains(':'), "{shown}");
        assert_eq!(when(0), "-");

        let mut one = row("a", None, 2);
        one.about = Some("Fix the harbour lights".into());
        assert_eq!(title(&one), "\"Fix the harbour lights\"");
        one.about = Some("등".repeat(WIDE + 1));
        assert_eq!(title(&one), format!("\"{}...\"", "등".repeat(WIDE)));
        one.title = Some("Lights".into());
        assert_eq!(title(&one), "Lights");

        let home = Some(Path::new("/people/nia"));
        assert_eq!(place(Some("/people/nia"), home), "~");
        assert_eq!(place(Some("/people/nia/src/app"), home), "~/src/app");
        assert_eq!(place(Some("/people/niall"), home), "/people/niall");
        let deep = format!("/srv/{}/app/web", "한".repeat(60));
        assert_eq!(place(Some(&deep), home), ".../app/web");
        let many = format!("/srv/{}/app/web", "harbour/".repeat(9));
        let short = place(Some(&many), home);
        assert!(
            short.starts_with(".../harbour/") && short.ends_with("/app/web"),
            "{short}"
        );
        assert_eq!(place(None, home), "-");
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
        let times = format!("{0}\t{0}", when(1));
        assert!(text.contains(&format!("1\tbad\tbroken\t{times}\tdamaged\t-\n")));
        let odd = format!("2\t../x\\n\tx\\t\\u{{1b}}\t{times}\tdamaged\t-\n");
        assert!(text.contains(&odd));
        assert!(text.ends_with("done\\r\t-\n"));
        for selector in [None, Some("1"), Some("bad"), Some("broken"), Some("2")] {
            assert_eq!(resolve(&rows, selector), Err("session is damaged"));
        }
        assert_eq!(resolve(&rows, Some("3")), Ok("old"));
    }

    fn usage(attempt: u64, miss: Option<&str>) -> Event {
        Event::Usage {
            delegated: None,
            rejected: false,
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
            cost_usd: None,
        }
    }

    #[test]
    fn expiration_requires_more_than_an_hour() {
        use psys_outlets::{
            usage::{Attempt, receipt},
            wire,
        };
        use psys_types::{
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
            rejected: false,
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
            assert_eq!(row["rejected"], false);
            assert_eq!(row.get("engine"), Some(&serde_json::Value::Null));
        }
    }

    #[test]
    fn table_preserves_retries_but_counts_only_accepted_measurements() {
        let mut rejected = usage(2, Some("provider_reason"));
        let Event::Usage { rejected: flag, .. } = &mut rejected else {
            unreachable!();
        };
        *flag = true;
        let mut retry = usage(3, None);
        let Event::Usage { plain, .. } = &mut retry else {
            unreachable!();
        };
        *plain = Some(0);
        let mut out = Vec::new();
        table(&mut out, [usage(1, Some("first")), rejected, retry]).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "REQUEST\tTRY\tPLAIN\tREAD\tWRITTEN\tOUTPUT\tMISS\tREJECTED\n\
             1\t1\t?\t0\t12\t?\tfirst\tfalse\n\
             1\t2\t?\t0\t12\t?\tprovider_reason\ttrue\n\
             1\t3\t0\t12\t12\t?\t-\tfalse\n\
             conversation\taccepted=2\tplain=0+?\tread=12\twritten=24\toutput=?\tmisses=1\trejected=1\n"
        );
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
            .map(|line| {
                let mut row: serde_json::Value = serde_json::from_str(line).unwrap();
                assert_eq!(
                    row.as_object_mut().unwrap().remove("engine"),
                    Some(serde_json::Value::Null)
                );
                serde_json::from_value::<Event>(row).unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(decoded, [usage(1, Some("first")), usage(2, None)]);
    }
}
