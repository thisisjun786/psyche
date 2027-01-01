// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::fixture::{gate, key};
use psys_session_journal::{Session, SessionStore};
use psys_types::{
    Anchors, Answer, ChildGrant, Delivery, Format, Lane, Limits, Message, MessageId, Note, Opening,
    RunId, Shortened, Stop,
};

type Journal = Session<SessionStore>;

fn opening(name: &str) -> Entry {
    Entry::Opened(Box::new(Opening {
        affinity: key(name),
        format: Format::Messages,
        model: "model".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 128,
        lane: Lane("chat".into()),
        fixed: String::new(),
        tail: String::new(),
        tools: vec![tool()],
        shape: None,
        grant: ChildGrant {
            folder: ".".into(),
            tools: vec![LOOK_BACK.into()],
            limits: Limits {
                turns: 4,
                retries: 1,
                deaths: 1,
                all_deaths: 1,
                ms: 1_000,
            },
        },
        parent: None,
    }))
}

pub(super) async fn open(db: &Sessions, name: &str) -> Journal {
    let store = db.create(&key(name)).unwrap();
    let mut s = Session::open(key(name), RunId(1), &gate(), store)
        .await
        .unwrap();
    s.record(opening(name)).await.unwrap();
    s
}

/// The seq of the words.
pub(super) async fn say(s: &mut Journal, id: u64, text: &str) -> u64 {
    let id = MessageId(id);
    let words = Entry::Words(Message {
        id,
        delivery: Delivery::Immediate,
        text: text.into(),
        files: vec![],
        speaker: None,
    });
    let seq = s.record(words).await.unwrap().seq;
    s.record(Entry::Placed(id)).await.unwrap();
    seq
}

pub(super) fn answer_of(blocks: Vec<Block>, end: Stop) -> Entry {
    Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks,
            end: Some(end),
            native_stop: None,
        },
    }
}

/// The seq of the result.
pub(super) async fn ran(s: &mut Journal, id: &str, tool: &str, how: How, result: ActResult) -> u64 {
    let call = Block::Call {
        id: id.into(),
        item_id: None,
        tool: tool.into(),
        args: Json(format!(r#"{{"query":"asked by {id}"}}"#)),
    };
    s.record(answer_of(vec![call], Stop::Calls)).await.unwrap();
    let (text, from) = match result {
        ActResult::Quoted { text, from, .. } => (text, from),
        ActResult::Completed(text) => (text, vec![]),
        other => panic!("{other:?}"),
    };
    let result = Entry::ToolResult {
        id: id.into(),
        view: 0..usize::MAX,
        text,
        how,
        from,
        gaps: Vec::new(),
        repeats: Vec::new(),
        files: Vec::new(),
    };
    s.record(result).await.unwrap().seq
}

pub(super) async fn shorten(s: &mut Journal) {
    let unknown = |item: &Item| match &item.event {
        Entry::ToolResult { id, how, .. } => (*how == How::Unknown).then(|| id.clone()),
        _ => None,
    };
    let summary = Entry::Shortened(Shortened {
        cut: s.items().unwrap().last().unwrap().seq,
        summary: "A handoff.".into(),
        from: vec![],
        notes: vec![],
        anchors: Anchors {
            unknown_outcomes: s.items().unwrap().iter().filter_map(unknown).collect(),
            ..Anchors::default()
        },
        reason: "budget".into(),
        views: vec![],
        marked: true,
    });
    s.record(summary).await.unwrap();
}

fn ask(db: &Sessions, name: &str, args: serde_json::Value) -> Result<ActResult, String> {
    let asked = serde_json::from_value(args).unwrap();
    answer(db.current(&key(name)).unwrap(), &key(name), asked)
}

fn text(db: &Sessions, name: &str, args: serde_json::Value) -> String {
    match ask(db, name, args) {
        Ok(ActResult::Quoted { text, .. } | ActResult::Completed(text)) | Err(text) => text,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_search_finds_replaced_text_without_regard_to_case_and_pages_its_matches() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let mut s = open(&db, "work").await;
    say(
        &mut s,
        1,
        "The İstanbul ferry leaves at NINE. 마지막 배는 열 시.",
    )
    .await;
    // Everything still shown needs no search.
    assert!(text(&db, "work", json!({"query":"ferry"})).starts_with("Nothing in this"));
    let long = format!("{}deep fault{}", "가".repeat(400), "🍊".repeat(400));
    let output = ran(
        &mut s,
        "a",
        "shell",
        How::Failed,
        ActResult::Completed(long),
    )
    .await;
    shorten(&mut s).await;
    say(&mut s, 2, "a later ferry").await;

    let shown = text(&db, "work", json!({"query":"FERRY LEAVES at nine"}));
    assert!(
        shown.contains("The İstanbul ferry leaves") && !shown.contains("later"),
        "{shown}"
    );
    assert!(shown.contains("[seq 2 | user message | bytes 0-"));
    assert!(text(&db, "work", json!({"query":"İSTANBUL FERRY"})).contains("[seq 2 "));
    // One uppercase letter can have two lowercase forms.
    for (words, query) in [
        ("Ο ΔΟΣ", "ο δος"),
        ("ο δος", "Ο ΔΟΣ"),
        ("die Straße", "STRASSE"),
        ("weiſe", "WEISE"),
    ] {
        assert_eq!(Phrase::new(query).find(words, 0).unwrap().end, words.len());
    }
    assert!(text(&db, "work", json!({"query":"배는 열"})).contains("마지막 배는 열 시."));
    // A place in the middle of characters of three and four bytes.
    let shown = text(&db, "work", json!({"query":"Deep Fault"}));
    assert!(shown.contains(&format!("[seq {output} | shell result, failed | bytes ")));
    assert!(shown.contains("가deep fault🍊"));
    let loose = text(&db, "work", json!({"query":"nine ferry the"}));
    assert!(
        loose.starts_with("No exact match.") && loose.contains("[seq 2 "),
        "{loose}"
    );
    assert!(text(&db, "work", json!({"query":"nothing like it"})).starts_with("No match"));

    let mut s = open(&db, "many").await;
    for id in 1..=23 {
        say(&mut s, id, &format!("plum number {id}.")).await;
    }
    shorten(&mut s).await;
    let mut found = 0;
    for skip in [0, 10, 20] {
        let page = text(&db, "many", json!({"query":"plum","offset":skip}));
        found += page.matches("plum number").count();
        let more = page.contains(&format!("continue this search with offset {}", skip + 10));
        assert_eq!(more, skip < 20, "{page}");
    }
    assert_eq!(found, 23);
    assert_eq!(
        text(&db, "many", json!({"query":"plum","offset":30})),
        "No more matches."
    );
}

#[tokio::test]
async fn pages_repeat_every_byte_once_and_split_no_character() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let mut s = open(&db, "work").await;
    let whole = "a한🍊é\n".repeat(9_000);
    let seq = ran(
        &mut s,
        "a",
        "read",
        How::Done,
        ActResult::Completed(whole.clone()),
    )
    .await;
    for limit in [1, 2, 3, 5, 7_001, 40_000, 9_000_000] {
        let (mut read, mut offset, mut calls) = (String::new(), 0, 0);
        loop {
            let args = json!({"seq":seq,"offset":offset,"limit":limit});
            let page = text(&db, "work", args);
            let (head, part) = page.split_once("]\n").unwrap();
            assert!(part.len() <= limit.clamp(4, MOST), "{limit} {}", part.len());
            read.push_str(part);
            calls += 1;
            let left = whole.len() - read.len();
            assert!(head.contains(&format!("remaining: {left}")), "{head}");
            if left == 0 {
                assert!(!head.contains("next_offset"));
                break;
            }
            offset = read.len();
            assert!(head.ends_with(&format!("next_offset: {offset}")), "{head}");
            // Small pages are the same all along.
            if limit < 100 && calls == 40 {
                break;
            }
        }
        assert!(whole.starts_with(&read), "{limit}");
        assert!(limit < 100 || read == whole);
    }
    // An offset inside a character starts at that character.
    let inside = text(&db, "work", json!({"seq":seq,"offset":2,"limit":3}));
    assert!(
        inside.contains("| bytes 1-4 of") && inside.ends_with("\n한"),
        "{inside}"
    );

    let end = format!("Item {seq} ends at byte {}.", whole.len());
    for offset in [whole.len() as u64, u64::MAX] {
        assert_eq!(text(&db, "work", json!({"seq":seq,"offset":offset})), end);
    }
    for wrong in [
        json!({}),
        json!({"query":" "}),
        json!({"query":"a","seq":1}),
    ] {
        assert!(ask(&db, "work", wrong).is_err());
    }
    assert!(ask(&db, "work", json!({"query":"가".repeat(800)})).is_err());
}

#[tokio::test]
async fn an_eight_megabyte_result_and_odd_outcomes_stay_readable() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let mut s = open(&db, "work").await;
    let big = format!("{}\nlast line 끝", "x".repeat(8 << 20));
    let big = ran(&mut s, "a", "shell", How::Done, ActResult::Completed(big)).await;
    let empty = ran(
        &mut s,
        "b",
        "shell",
        How::Done,
        ActResult::Completed(String::new()),
    )
    .await;
    let cut = ran(
        &mut s,
        "c",
        "shell",
        How::Cut,
        ActResult::Completed("half".into()),
    )
    .await;
    let unknown = ran(
        &mut s,
        "d",
        "write",
        How::Unknown,
        ActResult::Completed("?".into()),
    )
    .await;
    shorten(&mut s).await;
    let found = text(&db, "work", json!({"query":"last line"}));
    assert!(found.contains("last line 끝") && found.len() < 1_000);
    let end = text(&db, "work", json!({"seq":big,"offset":8 << 20}));
    assert!(end.contains("remaining: 0]\n\nlast line 끝"), "{end}");
    assert!(text(&db, "work", json!({"seq":empty})).starts_with("No message or result"));
    for (seq, label) in [
        (cut, "shell result, stopped"),
        (unknown, "write result, outcome unknown"),
    ] {
        assert!(text(&db, "work", json!({"seq":seq})).contains(label));
    }
}

#[tokio::test]
async fn private_notes_reasoning_and_its_own_results_are_never_returned() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let mut s = open(&db, "work").await;
    let note = |text: &str, seen| {
        let note = Note {
            text: text.into(),
            from: vec![SourceRef {
                id: "memory".into(),
                revision: 1,
            }],
            seen,
        };
        Entry::Note("recall".into(), note)
    };
    let hidden = note("hidden walrus", Seen::ModelOnly);
    let hidden = s.record(hidden).await.unwrap().seq;
    let shown = note("open walrus", Seen::Everyone);
    let shown = s.record(shown).await.unwrap().seq;
    let blocks = vec![
        Block::Opaque {
            provider: "anthropic-messages".into(),
            model: "model".into(),
            raw: Json(r#"{"type":"thinking","thinking":"opaque walrus"}"#.into()),
        },
        Block::Text("spoken walrus".into()),
    ];
    let spoken = s.record(answer_of(blocks, Stop::Done)).await.unwrap().seq;
    shorten(&mut s).await;

    let result = ask(&db, "work", json!({"query":"walrus"})).unwrap();
    let ActResult::Quoted {
        text: found, from, ..
    } = &result
    else {
        panic!()
    };
    assert!(found.contains("open walrus") && found.contains("spoken walrus"));
    assert!(
        !found.contains("hidden") && !found.contains("opaque"),
        "{found}"
    );
    // A note also carries where it came from.
    assert!(from.iter().any(|source| source.id == "memory"));
    assert!(text(&db, "work", json!({"seq":hidden})).starts_with("No message or result"));
    assert!(text(&db, "work", json!({"seq":shown})).ends_with("open walrus"));
    assert!(!text(&db, "work", json!({"seq":spoken})).contains("opaque"));

    // The recorded result is neither found nor read, and neither is the call.
    let own = ran(&mut s, "own", LOOK_BACK, How::Done, result.clone()).await;
    shorten(&mut s).await;
    let again = ask(&db, "work", json!({"query":"walrus"})).unwrap();
    assert_eq!(again, result);
    assert!(text(&db, "work", json!({"seq":own})).starts_with("No message or result"));
    assert!(text(&db, "work", json!({"query":"asked by own"})).starts_with("No match"));
}

#[tokio::test]
async fn it_reads_one_session_however_many_there_are() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let mut s = open(&db, "work").await;
    say(&mut s, 1, "the amber key").await;
    shorten(&mut s).await;
    let mut other = open(&db, "other").await;
    let theirs = say(&mut other, 1, "the amber secret of another talk").await;
    shorten(&mut other).await;
    drop(other);
    let ours = text(&db, "work", json!({"query":"amber"}));
    assert!(ours.contains("amber key") && !ours.contains("secret"));
    // The same number means this session's own line.
    assert!(!text(&db, "work", json!({"seq":theirs})).contains("secret"));

    // Whoever opens one of these siblings waits for a writer that never comes.
    let folder = std::fs::read_dir(dir.path()).unwrap().next().unwrap();
    let folder = folder.unwrap().path();
    for number in 0..200 {
        let path = folder.join(format!("s{number:08x}.jsonl"));
        let made = std::process::Command::new("mkfifo").arg(path).status();
        assert!(made.unwrap().success());
    }
    let (done, answers) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(text(&db, "work", json!({"query":"amber"})));
    });
    let wait = std::time::Duration::from_secs(20);
    assert_eq!(answers.recv_timeout(wait).unwrap(), ours);
}

#[tokio::test]
async fn a_withdrawal_empties_every_result_that_repeated_the_line_here_and_in_forks() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let mut s = open(&db, "work").await;
    let said = say(&mut s, 1, "My harbour pass is saffron-otter until May.").await;
    say(&mut s, 2, "The tide turns at six.").await;
    shorten(&mut s).await;
    let slice = ask(&db, "work", json!({"seq":said,"offset":18,"limit":9})).unwrap();
    assert!(
        matches!(&slice, ActResult::Quoted { text, .. } if text.ends_with(" saffron-")),
        "{slice:?}"
    );
    let wiped = ran(&mut s, "slice", LOOK_BACK, How::Done, slice.clone()).await;
    let tide = ask(&db, "work", json!({"query":"tide"})).unwrap();
    let kept = ran(&mut s, "tide", LOOK_BACK, How::Done, tide).await;
    let end = s.items().unwrap().last().unwrap().seq;
    let copy = db.fork(&key("work"), end, "copy").await.unwrap();

    let source = s.line_source(&s.items().unwrap()[said as usize - 1], 0);
    let withdrawn = Entry::Withdrawn {
        source: source.clone(),
    };
    s.record(withdrawn).await.unwrap();
    s.purge_withdrawals(&[source]).await.unwrap();
    // One that was still under way when the words were withdrawn.
    let late = ran(&mut s, "late", LOOK_BACK, How::Done, slice).await;
    let result = |items: &[Item], seq: u64| match &items[seq as usize - 1].event {
        Entry::ToolResult { text, .. } => text.clone(),
        other => panic!("{other:?}"),
    };
    let items = s.items().unwrap();
    assert_eq!(result(items, wiped), WITHDRAWN);
    assert_eq!(result(items, late), WITHDRAWN);
    assert!(result(items, kept).contains("tide turns at six"));
    drop(s);
    for name in ["work", &copy.name] {
        for query in ["saffron", "otter", "harbour pass"] {
            assert!(
                text(&db, name, json!({"query":query})).starts_with("No match"),
                "{name}"
            );
        }
        assert!(text(&db, name, json!({"seq":said})).starts_with("No message"));
        let stored = db.current(&key(name)).unwrap().items;
        assert!(!format!("{stored:?}").contains("saffron"), "{name}");
    }
    let raw = std::fs::read_dir(dir.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    for entry in std::fs::read_dir(raw.path()).unwrap() {
        let path = entry.unwrap().path();
        let raw = std::fs::read(&path).unwrap();
        let raw = String::from_utf8_lossy(&raw);
        let left = raw.lines().find(|line| line.contains("saffron"));
        assert_eq!(left, None, "{}", path.display());
    }
}

/// A request names the offset of each part it leaves out of the middle.
#[tokio::test]
async fn a_part_left_out_of_a_recent_result_can_be_searched_and_read_alone() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let mut s = open(&db, "work").await;
    let call = Block::Call {
        id: "build".into(),
        item_id: None,
        tool: "shell".into(),
        args: Json("{}".into()),
    };
    s.record(answer_of(vec![call], Stop::Calls)).await.unwrap();
    let log = "compiling\nwarning: 사과 unused\ntests ran\nwarning: pear unused\nfinished";
    let gap = |part: &str| {
        let start = log.find(part).unwrap();
        start..start + part.len()
    };
    let gaps = vec![gap("warning: 사과 unused"), gap("warning: pear unused")];
    let result = Entry::ToolResult {
        id: "build".into(),
        view: 0..usize::MAX,
        text: log.into(),
        how: How::Done,
        from: vec![],
        gaps: gaps.clone(),
        repeats: vec![],
        files: vec![],
    };
    let item = s.record(result).await.unwrap();
    // The marker in the request leads to exactly the bytes of its gap.
    let items = s.items().unwrap();
    let Entry::Opened(opening) = &items[0].event else {
        panic!()
    };
    let shown = psys_types::output::Display::new(Some(opening), None)
        .result(&item)
        .unwrap()
        .into_owned();
    for gap in &gaps {
        assert!(!shown.contains(&log[gap.clone()]));
        assert!(shown.contains(&format!("offset {}", gap.start)));
        let args = json!({"seq":item.seq,"offset":gap.start,"limit":gap.len()});
        let read = text(&db, "work", args);
        assert!(
            read.ends_with(&format!("]\n{}", &log[gap.clone()])),
            "{read}"
        );
    }
    // Nothing was summarized, yet the hidden part is found.
    assert!(text(&db, "work", json!({"query":"사과"})).contains(&format!("seq {}", item.seq)));
}

/// One folded result of 200 lines, and the offset of each of its five gaps.
async fn folded(s: &mut Journal) -> (u64, String, Vec<Range<usize>>) {
    let log: String = (0..200).map(|n| format!("line {n:03} of it\n")).collect();
    let line = log.len() / 200;
    let gaps: Vec<_> = (0..5)
        .map(|n| (n * 40 + 10) * line..(n * 40 + 40) * line)
        .collect();
    let call = Block::Call {
        id: "build".into(),
        item_id: None,
        tool: "shell".into(),
        args: Json("{}".into()),
    };
    s.record(answer_of(vec![call], Stop::Calls)).await.unwrap();
    let result = Entry::ToolResult {
        id: "build".into(),
        view: 0..usize::MAX,
        text: log.clone(),
        how: How::Done,
        from: vec![],
        gaps: gaps.clone(),
        repeats: vec![],
        files: vec![],
    };
    (s.record(result).await.unwrap().seq, log, gaps)
}

/// Ask, and record the call with its answer as a session does.
async fn looked(
    db: &Sessions,
    s: &mut Journal,
    id: &str,
    args: serde_json::Value,
) -> (u64, String) {
    let call = Block::Call {
        id: id.into(),
        item_id: None,
        tool: LOOK_BACK.into(),
        args: Json(args.to_string()),
    };
    s.record(answer_of(vec![call], Stop::Calls)).await.unwrap();
    let (text, from) = match ask(db, "work", args).unwrap() {
        ActResult::Quoted { text, from, .. } => (text, from),
        ActResult::Completed(text) => (text, vec![]),
        other => panic!("{other:?}"),
    };
    let result = Entry::ToolResult {
        id: id.into(),
        view: 0..usize::MAX,
        text: text.clone(),
        how: How::Done,
        from,
        gaps: vec![],
        repeats: vec![],
        files: vec![],
    };
    (s.record(result).await.unwrap().seq, text)
}

#[tokio::test]
async fn a_page_that_is_still_shown_is_not_repeated_and_one_that_is_gone_is() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let mut s = open(&db, "work").await;
    say(&mut s, 1, "Look.").await;
    let (seq, log, gaps) = folded(&mut s).await;
    let read = json!({"seq":seq,"offset":gaps[0].start});
    let (_, first) = looked(&db, &mut s, "one", read.clone()).await;
    // Without a limit the page ends with the gap. The rest is on screen.
    assert!(first.ends_with(&format!("]\n{}", &log[gaps[0].clone()])));
    assert!(first.contains("| what follows is still shown]") && !first.contains("next_offset"));

    // The same page and a part of it, also after another message.
    let part = json!({"seq":seq,"offset":gaps[0].start + 5,"limit":20});
    for (message, id, again) in [(2, "two", read.clone()), (3, "three", part)] {
        let (_, text) = looked(&db, &mut s, id, again).await;
        assert!(text.contains("already shown") && text.len() < 200, "{text}");
        say(&mut s, message, "And?").await;
    }
    // A page that reaches further brings something new.
    let wide = json!({"seq":seq,"offset":gaps[0].start,"limit":gaps[0].len() + 1});
    assert!(text(&db, "work", wide).starts_with("[seq "));
    // A summary takes the page out of the request, so it can be read again.
    shorten(&mut s).await;
    assert!(text(&db, "work", read).contains(&log[gaps[0].clone()]));
}

/// An overflow can narrow the view to the end of a result and keep its gaps.
#[tokio::test]
async fn a_gap_before_the_view_leads_on_to_what_is_hidden_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let mut s = open(&db, "work").await;
    say(&mut s, 1, "Look.").await;
    let (seq, log, gaps) = folded(&mut s).await;
    let narrowed = Entry::Shortened(Shortened {
        cut: seq - 2,
        summary: "A handoff.".into(),
        from: vec![],
        notes: vec![],
        anchors: Anchors::default(),
        reason: "budget".into(),
        views: vec![(seq, gaps[2].end..log.len())],
        marked: true,
    });
    s.record(narrowed).await.unwrap();
    let read = |at: usize| text(&db, "work", json!({"seq":seq,"offset":at}));
    let hidden = read(gaps[0].start);
    assert!(!hidden.contains("still shown"), "{hidden}");
    assert!(hidden.ends_with(&log[gaps[0].start..]));
    let shown = read(gaps[3].start);
    assert!(shown.contains("| what follows is still shown]"), "{shown}");
    assert!(shown.ends_with(&log[gaps[3].clone()]));
}

#[tokio::test]
async fn a_withdrawn_page_counts_for_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let mut s = open(&db, "work").await;
    say(&mut s, 1, "Look.").await;
    let (seq, log, gaps) = folded(&mut s).await;
    let read = json!({"seq":seq,"offset":gaps[0].start});
    let (page, _) = looked(&db, &mut s, "one", read.clone()).await;
    drop(s);
    let record = db.current(&key("work")).unwrap();
    let mut entries = record;
    for item in &mut entries.items {
        if let (true, Entry::ToolResult { text, .. }) = (item.seq == page, &mut item.event) {
            *text = WITHDRAWN.into();
        }
    }
    let asked = serde_json::from_value(read).unwrap();
    let Ok(ActResult::Quoted { text, .. }) = answer(entries, &key("work"), asked) else {
        panic!("refused")
    };
    assert!(text.contains(&log[gaps[0].clone()]));
}

/// What a model did that read every gap: it paid for each page on every request.
#[tokio::test]
async fn a_turn_reads_three_places_of_a_shortened_result_and_can_still_get_all_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let mut s = open(&db, "work").await;
    say(&mut s, 1, "Look.").await;
    let (seq, log, gaps) = folded(&mut s).await;
    let at = |gap: &Range<usize>| json!({"seq":seq,"offset":gap.start});
    for (n, gap) in gaps[..PLACES].iter().enumerate() {
        let (_, page) = looked(&db, &mut s, &format!("gap{n}"), at(gap)).await;
        assert!(page.ends_with(&log[gap.clone()]), "{page}");
    }
    for n in 0..4 {
        let (_, text) = looked(&db, &mut s, &format!("more{n}"), at(&gaps[3])).await;
        assert!(text.starts_with("3 places") && text.len() < 300, "{text}");
    }
    // Reading on from a page is no place of its own.
    let record = db.current(&key("work")).unwrap();
    assert_eq!(View::new(record, &key("work")).record().pages.len(), PLACES);
    // A search finds the missing detail, and reading on has no limit.
    let (_, found) = looked(&db, &mut s, "find", json!({"query":"line 145"})).await;
    assert!(found.contains("line 145 of it"), "{found}");
    let mut next = gaps[2].end;
    for n in 0.. {
        let args = json!({"seq":seq,"offset":next,"limit":300});
        let (_, page) = looked(&db, &mut s, &format!("on{n}"), args).await;
        let (head, part) = page.split_once("]\n").unwrap();
        assert!(log[next..].starts_with(part), "{head}");
        next += part.len();
        if !head.contains("next_offset") {
            break;
        }
    }
    assert_eq!(next, log.len());
    // The next message starts over.
    say(&mut s, 2, "Show me the second one.").await;
    let fresh = json!({"seq":seq,"offset":gaps[0].start - 30,"limit":60});
    assert!(text(&db, "work", fresh).starts_with("[seq "));
}

#[tokio::test]
async fn a_result_that_was_not_shortened_has_no_limit_on_its_places() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let mut s = open(&db, "work").await;
    say(&mut s, 1, "Look.").await;
    let whole = ActResult::Completed("0123456789".repeat(100));
    let seq = ran(&mut s, "log", "shell", How::Done, whole).await;
    shorten(&mut s).await;
    for n in 0..9 {
        let args = json!({"seq":seq,"offset":n * 100,"limit":50});
        let (_, page) = looked(&db, &mut s, &format!("p{n}"), args).await;
        assert!(page.starts_with("[seq "), "{page}");
    }
}

#[tokio::test]
async fn a_file_beside_open_work_stays_attached_through_a_summary() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let mut s = open(&db, "work").await;
    say(&mut s, 1, "Look at it and send it.").await;
    let call = |id: &str| Block::Call {
        id: id.into(),
        item_id: None,
        tool: id.into(),
        args: Json("{}".into()),
    };
    let calls = vec![call("read"), call("send")];
    s.record(answer_of(calls, Stop::Calls)).await.unwrap();
    let file = FileRef {
        sha256: "a".repeat(64),
        size: 5,
        mime: "image/png".into(),
        name: "rose.png".into(),
    };
    let result = |id: &str, how, files| Entry::ToolResult {
        id: id.into(),
        view: 0..usize::MAX,
        text: format!("{id} ended"),
        how,
        from: vec![],
        gaps: vec![],
        repeats: vec![],
        files,
    };
    let read = result("read", How::Done, vec![file]);
    let seq = s.record(read).await.unwrap().seq;
    s.record(result("send", How::Unknown, vec![]))
        .await
        .unwrap();
    // The unknown outcome keeps every result of its answer in the request.
    shorten(&mut s).await;
    let Ok(ActResult::Quoted { text, files, .. }) = ask(&db, "work", json!({ "seq": seq })) else {
        panic!("a result to read");
    };
    assert!(
        text.contains("[rose.png · image · still attached]"),
        "{text}"
    );
    assert!(files.is_empty());
}
