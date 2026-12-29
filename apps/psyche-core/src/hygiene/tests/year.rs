// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A year of use in virtual time, through the same parts a live session opens:
//! the PostgreSQL seat, the memory worker with its upkeep, recall and the open
//! decisions. Statements are extracted by a script, so no model is called.
use super::*;
use crate::{
    pieria::questions::Questions,
    protocol::{DecisionChoice, Event},
    seat::{Selected, select_for_chat},
};
use psyche_cognition::mind::{
    claim::Kind,
    decision::Event as Change,
    ports::View,
    recall::{Selection, trace},
};
use psyche_kit::exclusions::Exclusions;
use psyche_outlets::outlets::{Heard, HeardIn, Opening as OpeningNote, OpeningIn, Outlet, Plug};
use psyche_recall_pg::memory::Entry;
use tokio_postgres::NoTls;

const DAY: u64 = DAY_MS as u64;

/// A conversation every third day, and one day over a year.
const EVERY: u64 = 3;
const LAST: u64 = 366;
const REMARKS: usize = 22;

/// Passing remarks, none like another.
fn noise(day: u64) -> Vec<String> {
    const THINGS: [&str; 11] = [
        "kettle",
        "bicycle",
        "sweater",
        "notebook",
        "umbrella",
        "sandwich",
        "newspaper",
        "lantern",
        "teapot",
        "blanket",
        "calendar",
    ];
    (0..)
        .zip(THINGS.iter().cycle().take(REMARKS))
        .map(|(n, thing)| format!("The {thing} tally came to {}.", 10_000 + day * 10 + n))
        .collect()
}

/// The first thing said on a day after the remarks.
fn line(day: u64) -> String {
    format!("line/{day}/{REMARKS}")
}

fn orchard(day: u64) -> bool {
    day > EVERY && day % 12 == 3
}

/// What else is said on a day.
fn fact(day: u64) -> Vec<String> {
    let said: &[&str] = match day {
        0 => &[
            "The spare key hangs behind the cellar ladder.",
            "Always answer in metric units.",
        ],
        3 => &[
            "The dentist is Ilse Brandt.",
            "The plumber is Otto Lindqvist.",
        ],
        6 => &["Orchard parcel vesper was planted."],
        9 => &["The clinic code word is marzipan."],
        12 => &["The locker combination is 4417."],
        201 => &["The locker combination is 9023."],
        _ if orchard(day) => return vec![format!("Orchard parcel {day} was weighed.")],
        _ => &[],
    };
    said.iter().map(|text| (*text).into()).collect()
}

struct Year {
    diary: Arc<Diary>,
    seat: Arc<dyn CoreSeat>,
    view: Arc<MemoryView>,
    engine: Engine,
    hygiene: Arc<Hygiene>,
    worker: Tended,
    start: u64,
}

impl Year {
    fn at(&self, day: u64) -> At {
        At(self.start + day * DAY)
    }

    async fn work(&self, now: At) {
        work(&self.worker, self.seat.as_ref(), now).await;
    }

    async fn note(&self, day: u64, words: &str) -> Option<psyche_types::Note> {
        let input = HeardIn {
            owner: owner(),
            session: format!("ask/{day}/{words}"),
            words: words.into(),
        };
        let cx = cx(self.at(day), Heard::LIMIT_MS);
        let notes = Plug::<Heard>::at(&self.engine, &input, &cx).await;
        notes.unwrap().pop()
    }

    async fn ask(&self, day: u64, words: &str) -> String {
        let note = self.note(day, words).await;
        note.map_or_else(String::new, |n| n.text)
    }

    /// One conversation: recall, an answer in the memory's words, the end.
    async fn converse(&self, day: u64, words: &str, answer: &str) {
        let note = self.note(day, words).await.expect("something to recall");
        let given = What::Noted {
            plug: "moirai.heard".into(),
            text: note.text,
            from: note.from,
        };
        let at = At(self.at(day).0 + 1);
        let lines = vec![person(words), given, agent(answer)];
        self.diary.add(&format!("talk{day}"), at, lines);
        self.work(at).await;
    }

    async fn rows(&self, day: u64) -> Vec<Entry> {
        let live = Authority(self.seat.as_ref());
        let now = moment(self.at(day));
        self.hygiene.book(&live).read(now).await.unwrap()
    }

    /// How many memories are working and how many are archived.
    async fn sizes(&self) -> (i64, i64) {
        let db = self.hygiene.store.pool.get().await.unwrap();
        let row = db
            .query_one(
                "SELECT count(*) FILTER (WHERE working),count(*) FILTER (WHERE NOT working)
                 FROM psyche_seat.memories WHERE payload IS NOT NULL",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    }

    async fn row(&self, day: u64, text: &str) -> Entry {
        let rows = self.rows(day).await;
        let found = |row: &Entry| row.stored.memory.text.contains(text);
        rows.into_iter().find(found).expect(text)
    }

    async fn withdraw(&self, line: &str) {
        self.seat.withdraw_source(line).await.unwrap();
        self.diary.withdraw(line);
    }

    async fn pages(&self) -> Vec<(u64, Claim)> {
        let mut found = vec![];
        let mut after = 0;
        loop {
            let page = self.seat.read(engine::NAME, &owner(), after, 500).await;
            let page = page.unwrap();
            let Some(last) = page.last() else {
                return found;
            };
            after = last.seq;
            for row in page {
                if row.proposal.kind == engine::kind::CLAIM {
                    let claim: Claim = serde_json::from_str(&row.proposal.body.0).unwrap();
                    if claim.kind == Kind::Page {
                        found.push((row.seq, claim));
                    }
                }
            }
        }
    }
}

async fn sql(url: &str, text: &str) -> Vec<tokio_postgres::SimpleQueryMessage> {
    let (config, _) = psyche_seat_pg::local_config(url).unwrap();
    let (db, driver) = config.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    db.simple_query(text).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires disposable PostgreSQL 18 and database creation"]
async fn a_year_of_memories_stays_small_exact_and_forgets_for_good() {
    let base = std::env::var("PSYCHE_RECOVERY_TEST_URL").expect("disposable local PostgreSQL 18");
    let name = format!("year_{}", std::process::id());
    sql(&base, &format!("CREATE DATABASE {name}")).await;
    let url = if base.starts_with("postgres") {
        let sep = if base.contains('?') { '&' } else { '?' };
        format!("{base}{sep}dbname={name}")
    } else {
        format!("{base} dbname={name}")
    };
    let run = tokio::spawn(live(url)).await;
    sql(&base, &format!("DROP DATABASE {name} WITH (FORCE)")).await;
    run.unwrap();
}

async fn live(url: String) {
    let dir = tempfile::tempdir().unwrap();
    let mut hidden = vec![];
    let selected = select_for_chat(dir.path(), Some(url.as_ref()), &mut hidden).await;
    let Selected { seat, index, .. } = selected.map_err(|e| e.1).unwrap();
    seat.start(engine::NAME).await.unwrap();
    let diary = Arc::new(Diary::default());
    let view = Arc::new(MemoryView::default());
    let hygiene = Arc::new(Hygiene::new(
        index.unwrap().memories(),
        seat.clone(),
        diary.clone(),
        owner(),
    ));
    let engine =
        crate::live::memory_engine(seat.clone(), diary.clone(), view.clone(), "scripted".into())
            .with_usage(hygiene.clone());
    let start = psyche_model::Clock::now(&crate::live::Wall).0;
    let kept = Some(hygiene.clone());
    let worker = Tended::new(engine.clone(), diary.clone(), kept, At(start));
    let year = Year {
        diary,
        seat: seat.clone(),
        view,
        engine,
        hygiene,
        worker,
        start,
    };

    let rules = Exclusions::open(dir.path(), &owner(), &[]).unwrap();
    let questions = Questions::new(seat, owner(), "/work", rules);
    questions.open().await.unwrap();
    let mut decisions = vec![];
    for (line, text) in [("line/bank", "Which bank"), ("line/boat", "Which boat")] {
        let listed = questions.note(1, source(line), text).await.unwrap();
        let Event::Undecided { decisions: all, .. } = listed else {
            panic!("{listed:?}")
        };
        let new = all.into_iter().find(|d| d.text == text).unwrap();
        decisions.push(new.decision);
    }
    let [bank, boat] = decisions.try_into().unwrap();
    let pin = questions.decide(2, &boat, DecisionChoice::Pin).await;
    pin.unwrap();

    let (mut largest, mut archived) = (0, 0);
    for day in (0..=LAST).step_by(EVERY as usize) {
        let said = [noise(day), fact(day)].concat();
        let lines = said.iter().map(|text| person(text)).collect();
        let morning = year.at(day);
        year.diary.add(&day.to_string(), morning, lines);
        // The process ends right after it wrote its statements down, and then
        // nobody comes back for three weeks.
        if day == 240 {
            let killed = Tended::new(year.engine.clone(), year.diary.clone(), None, morning);
            work(&killed, year.seat.as_ref(), morning).await;
        }
        if (240..261).contains(&day) {
            continue;
        }
        if day == 261 {
            absence(&year, morning).await;
        }
        year.work(morning).await;
        // Pages wait until the conversation rests.
        year.work(At(morning.0 + REST_MS)).await;
        if orchard(day) {
            let (_, page) = year.pages().await.pop().expect("a page");
            assert!(
                page.text.contains(&format!("parcel {day}")),
                "{}",
                page.text
            );
        }
        if day % 24 == 21 && day <= 141 {
            let answer = "That is Ilse Brandt.";
            year.converse(day, "Who is my dentist?", answer).await;
        }
        match day {
            99 => {
                assert!(!year.row(day, "marzipan").await.working);
                let note = year.ask(day, "What is the clinic code word?").await;
                assert!(note.contains("marzipan"), "{note}");
                let drawn = year.pages().await;
                assert!(drawn.iter().any(|(_, page)| page.text.contains("vesper")));
                year.withdraw(&line(9)).await;
                year.withdraw(&line(6)).await;
            }
            150 => ties(&year, day).await,
            _ => {}
        }
        let (working, rest) = year.sizes().await;
        largest = largest.max(working);
        archived = rest;
    }

    // Thirty days of remarks, whatever the year brought.
    let rows = year.rows(LAST).await;
    println!("{} memories, at most {largest} working", rows.len());
    assert!(rows.len() > 2_500, "{}", rows.len());
    assert!(largest < 260, "{largest} working");
    assert!(archived > 2_300, "{archived} archived");
    for row in &rows {
        let m = &row.stored.memory;
        let used = row.stored.usage.last_used_at.unwrap_or(m.created_at);
        let young = moment(year.at(LAST)).0 - used.0 < WORKING_MS;
        let kept = young || m.retention == Retention::Permanent;
        assert_eq!(row.working, kept, "{row:?}");
    }

    silence(&year).await;

    // Learned a year ago and never used, but asked about directly.
    assert!(!year.row(LAST, "cellar ladder").await.working);
    let note = year.ask(LAST, "Where does the spare key hang?").await;
    let key = "The spare key hangs behind the cellar ladder.";
    assert!(note.contains(key), "{note}");
    let locker = year.ask(LAST, "What is the locker combination?").await;
    assert!(locker.contains("9023"), "{locker}");
    // Why it was given is stored beside the memory with the next upkeep.
    year.hygiene.tend(year.at(LAST)).await.unwrap();
    let rank = year.row(LAST, "9023").await.stored.ranked.unwrap();
    assert_eq!(rank.at, moment(year.at(LAST)));
    assert_eq!(rank.audit.selection, Selection::Selected);

    // A standing request is given before anyone asks.
    let input = OpeningIn {
        owner: owner(),
        session: "opening".into(),
    };
    let now = cx(year.at(LAST), OpeningNote::LIMIT_MS);
    let opening = Plug::<OpeningNote>::at(&year.engine, &input, &now).await;
    let opening = opening.unwrap();
    let standing = |n: &psyche_types::Note| n.text.contains("metric units");
    assert!(opening.iter().any(standing), "{opening:?}");

    nothing_leaks(&year, &url).await;
    review(&questions, &year, &bank, &boat).await;
}

/// Coming back stores what was left before it thins anything out.
async fn absence(year: &Year, now: At) {
    let db = year.hygiene.store.pool.get().await.unwrap();
    db.batch_execute(
        "CREATE FUNCTION fault() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'interrupted'; END $$;
         CREATE TRIGGER fault BEFORE INSERT ON psyche_seat.memories
         FOR EACH ROW EXECUTE FUNCTION fault()",
    )
    .await
    .unwrap();
    // Far more exchanges than one batch holds. The first is given an archived
    // memory, and all of them use it.
    const USES: u64 = 100;
    let restarted = || {
        Hygiene::new(
            year.hygiene.store.clone(),
            year.seat.clone(),
            year.diary.clone(),
            owner(),
        )
    };
    let plumber = year.row(261, "Lindqvist").await.stored;
    for n in 0..USES {
        let mut lines = vec![
            person("Who is my plumber?"),
            agent("That is Otto Lindqvist."),
        ];
        if n == 0 {
            lines.insert(1, noted(&[sequence(&plumber.memory.source).unwrap()]));
        }
        let at = At(year.at(241).0 + n * 1_000);
        year.diary.add(&format!("missed/{n}"), at, lines);
    }
    let before = year.sizes().await;
    // A second session of the same person has been idle since.
    let idle = restarted();
    idle.state().until = Some(At(year.at(241).0 - 1));
    assert!(year.hygiene.open(now).await.is_err());
    assert_eq!(year.sizes().await, before);
    db.batch_execute("DROP TRIGGER fault ON psyche_seat.memories")
        .await
        .unwrap();
    let settled = year.hygiene.open(now).await.unwrap();
    assert!(settled.archived > 100, "{settled:?}");
    let after = year.sizes().await;
    let left = REMARKS as i64;
    assert_eq!(after.0 + after.1, before.0 + before.1 + left);
    assert_eq!(after.1, before.1 + settled.archived as i64);
    // Each one counts, and counts once after another start.
    let uses = async || year.row(261, "Lindqvist").await.stored.usage;
    let used = uses().await;
    assert_eq!(used.confirmed, plumber.usage.confirmed + USES);
    assert_eq!(used.exposures, plumber.usage.exposures + 1);
    assert_eq!(restarted().open(now).await.unwrap().counted, 0);
    assert_eq!(idle.open(now).await.unwrap().counted, 0);
    assert_eq!(uses().await, used);
    // Children of the first two settle only now. Just the handoff is new, and
    // it counts once, whether this process or the next one sees it.
    for (n, id) in [(1, "run/missed/0"), (2, "run/missed/1")] {
        let at = At(now.0 + n);
        year.diary.settle(id, at, "Call Otto Lindqvist.");
        let settled = if n == 1 {
            year.hygiene.tend(at).await
        } else {
            restarted().open(at).await
        };
        assert_eq!(settled.unwrap().counted, 1);
        year.diary.settle(id, at, "Call Otto Lindqvist again.");
        assert_eq!(restarted().open(at).await.unwrap().counted, 0);
    }
    let mut expected = used;
    expected.handoffs += 2;
    expected.last_used_at = Some(moment(At(now.0 + 2)));
    assert_eq!(uses().await, expected);
}

/// Nobody says anything, and the next memory still leaves on time.
async fn silence(year: &Year) {
    let now = At(year.at(LAST).0 + REST_MS);
    year.work(now).await;
    let due = year.worker.wake_at(&owner(), now).await.unwrap().unwrap();
    assert!(due > now);
    let (working, archived) = year.sizes().await;
    year.work(At(due.0 - 1)).await;
    assert_eq!(year.sizes().await, (working, archived));
    year.work(due).await;
    assert!(year.sizes().await.1 > archived);
    let next = year.worker.wake_at(&owner(), due).await.unwrap();
    assert!(next.is_some_and(|at| at > due), "{next:?}");
}

/// Equal relevance is decided by use, which fades. More relevance always wins.
async fn ties(year: &Year, day: u64) {
    let live = Authority(year.seat.as_ref());
    let book = year.hygiene.book(&live);
    let first = async |day: u64, words: &str| {
        let hits = book.search(moment(year.at(day)), words, 5).await.unwrap();
        for pair in hits.audit.windows(2) {
            let [a, b] = [pair[0].1.reason, pair[1].1.reason];
            let use_of =
                |r: psyche_cognition::mind::recall::RankReason| (r.effective_bucket, r.recency);
            let tied = a.relevance == b.relevance && use_of(a) >= use_of(b);
            assert!(a.relevance > b.relevance || tied, "{a:?} {b:?}");
        }
        (hits.selected[0].text.clone(), hits.audit[0].1.reason)
    };
    let brandt = year.row(day, "The dentist").await;
    // Days 21, 45, 69, 93, 117 and 141.
    let usage = brandt.stored.usage;
    assert_eq!(usage.confirmed, 6);
    assert_eq!(usage.last_used_at.unwrap().0, year.at(141).0 as i64 + 1);
    assert!(usage.exposures >= 6);
    assert!(brandt.working);
    assert!(!year.row(day, "Lindqvist").await.working);
    for (day, bucket, decay) in [(150, 2, 0), (171, 2, 0), (172, 1, 1), (321, 1, 1)] {
        let (text, reason) = first(day, "is").await;
        assert!(text.contains("Brandt"), "{day}: {text}");
        let found = (reason.effective_bucket, reason.decay);
        assert_eq!(found, (bucket, decay), "{day}");
    }
    // Half a year unused, it is no habit any more. The newest comes first.
    let (text, reason) = first(322, "is").await;
    assert_eq!(
        (&*text, reason.effective_bucket),
        ("The locker combination is 4417.", 0)
    );
    let (text, _) = first(day, "plumber").await;
    assert!(text.contains("Lindqvist"), "{text}");
}

async fn nothing_leaks(year: &Year, url: &str) {
    const GONE: [&str; 2] = ["marzipan", "vesper"];
    let clean = |text: &str| GONE.iter().all(|word| !text.contains(word));
    for words in [
        "What is the clinic code word?",
        "Is it marzipan?",
        "Was Orchard parcel vesper planted?",
        "What happened with Orchard?",
    ] {
        let note = year.ask(LAST, words).await;
        assert!(clean(&note), "{words}: {note}");
    }
    let rows = year.rows(LAST).await;
    assert!(rows.iter().all(|row| clean(&row.stored.memory.text)));
    let live = Authority(year.seat.as_ref());
    for word in GONE {
        let now = moment(year.at(LAST));
        let hits = year.hygiene.book(&live).search(now, word, 5).await.unwrap();
        assert!(hits.audit.is_empty());
    }
    // Pages drawn again from what is left, and every source they lead back to.
    let pages = year.pages().await;
    let (seq, page) = pages.last().expect("a page");
    assert!(page.text.contains("parcel 363"), "{}", page.text);
    assert!(pages.iter().all(|(_, page)| clean(&page.text)));
    let traced = trace(year.view.as_ref(), &owner(), *seq).await.unwrap();
    assert!(traced.lines.len() > 20, "{}", traced.lines.len());
    assert!(traced.lines.iter().all(|line| clean(&line.text)));
    let lines = [line(6), line(9)].map(|id| Ref::from(&source(&id)));
    let found = year.view.lines(&owner(), &lines, 0).await.unwrap();
    assert!(found.is_empty());
    // Not even in the stored bytes.
    let left = sql(
        url,
        "SELECT (SELECT count(*) FROM psyche_seat.memories m WHERE m::text ~ 'marzipan|vesper')
              + (SELECT count(*) FROM psyche_seat.records r WHERE r::text ~ 'marzipan|vesper')",
    )
    .await;
    let left = left.iter().find_map(|m| match m {
        tokio_postgres::SimpleQueryMessage::Row(row) => row.get(0),
        _ => None,
    });
    assert_eq!(left, Some("0"));
}

/// Reviewed at 90 days, reported at 183, lapsed at 365 unless pinned.
async fn review(questions: &Questions, year: &Year, bank: &str, boat: &str) {
    // Both were noted shortly after the year began.
    let after = |days| Moment(year.at(days).0 as i64 + DAY_MS / 24);
    let before = |days| moment(year.at(days));
    let due = async |now| match questions.due_at(now).await.unwrap() {
        Some(Event::DecisionQuestion { decision, .. }) => Some(decision),
        _ => None,
    };
    let overdue = async |now| {
        let found = questions.overdue_at(now).await.unwrap();
        let ids = found.here.into_iter().map(|(id, ..)| id);
        ids.collect::<std::collections::BTreeSet<_>>()
    };
    let both = [bank, boat].map(str::to_owned).into();
    assert_eq!(due(before(90)).await, None);
    // Asking without a receipt changes nothing.
    for _ in 0..2 {
        assert_eq!(due(after(90)).await.as_deref(), Some(bank));
    }
    let asked = Change::Delivered { at: after(90) };
    questions.change_at(bank, asked, after(90)).await.unwrap();
    // The next one follows, and the first rests for 14 days.
    assert_eq!(due(after(90)).await.as_deref(), Some(boat));
    let asked = Change::Delivered { at: after(91) };
    questions.change_at(boat, asked, after(91)).await.unwrap();
    assert_eq!(due(Moment(after(104).0 - 1)).await, None);
    assert_eq!(due(after(104)).await.as_deref(), Some(bank));

    assert!(overdue(before(183)).await.is_empty());
    assert_eq!(overdue(after(183)).await, both);
    assert_eq!(overdue(before(365)).await, both);
    // Pinned, it stays open and is still reported.
    assert_eq!(overdue(after(365)).await, [boat.to_owned()].into());
    assert_eq!(due(after(365)).await.as_deref(), Some(boat));
}
