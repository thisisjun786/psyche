// SPDX-License-Identifier: AGPL-3.0-only
//! What a tool can print, a page can be called and a person can paste. None of it may
//! stop the view for everything after it.
use super::*;
use psys_cognition::mind::recall::{Query, recall};
use std::time::Duration;

fn said(id: &str, place: u64, text: String) -> Said {
    Said {
        source: Ref {
            id: id.into(),
            revision: 1,
        },
        of: None,
        utc_offset_min: None,
        session: "s".into(),
        place,
        speaker: "A".into(),
        person: false,
        other: false,
        at: Moment(1),
        text,
    }
}

fn claim(text: &str, about: &str) -> Claim {
    Claim {
        kind: Kind::Hearsay,
        confidence: None,
        other: false,
        visibility: Default::default(),
        layer: Default::default(),
        revision_state: None,
        holder: "page".into(),
        origin: None,
        text: text.into(),
        relation: None,
        about: vec![about.into()],
        held: Span::default(),
        said_at: Some(Moment(1)),
        utc_offset_min: None,
        held_utc_offset_min: None,
        learned_at: Moment(1),
        fiction: false,
        evidence: vec![],
        derived_from: vec![],
        replaces: None,
    }
}

fn batch(record: u64, said: Vec<Said>, claims: Vec<(u64, Claim)>) -> Batch {
    Batch {
        said: said.into_iter().map(|line| (line, vec![])).collect(),
        claims: claims.into_iter().map(|(n, c)| (n, c, vec![])).collect(),
        upto: Mark {
            record,
            ..Mark::default()
        },
        ..Batch::default()
    }
}

async fn found(view: &PgView, owner: &Owner, words: &str) -> Vec<Item> {
    let hits = view.by_words(owner, words, Scope::default(), 9).await;
    hits.unwrap().into_iter().map(|hit| hit.item).collect()
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn a_nul_stops_neither_the_index_nor_a_question() {
    let view = PgView::new(pool(), 2).await.unwrap();
    let owner = Owner::new("p", "nul", "a").unwrap();
    view.clear(&owner).await.unwrap();
    let listed = said("ls", 1, "main\0harbor\0".into());
    let told = claim("The quay\0is closed.", "the\0quay");
    let first = batch(1, vec![listed.clone()], vec![(1, told)]);
    view.apply(&owner, &first).await.unwrap();
    // The other way in, for lines that were missed.
    let missed = said("find", 2, "a\0lantern".into());
    let filled = view.supplement(&owner, first.upto, std::slice::from_ref(&missed), &[]);
    assert!(filled.await.unwrap());
    let harbor = Item::Said(listed.source.clone());
    assert_eq!(found(&view, &owner, "harbor").await[0], harbor);
    assert_eq!(found(&view, &owner, "harbor\0").await, [harbor]);
    assert_eq!(found(&view, &owner, "lantern").await.len(), 1);
    assert_eq!(found(&view, &owner, "quay").await, [Item::Claim(1)]);
    let names = ["the\0quay".to_owned()];
    let linked = view.by_links(&owner, &[], &names, Scope::default(), 9);
    assert_eq!(linked.await.unwrap()[0].item, Item::Claim(1));
    let kept = view.lines(&owner, &[listed.source], 0).await.unwrap();
    assert_eq!(kept[0].text, "main harbor ");
}

/// `seq 1 200000` has more different words than a `tsvector` holds.
#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn a_huge_output_is_found_by_its_start_and_the_next_line_still_gets_in() {
    let view = PgView::new(pool(), 2).await.unwrap();
    let owner = Owner::new("p", "huge", "a").unwrap();
    view.clear(&owner).await.unwrap();
    let digits: String = (1..=200_000).map(|n| format!("{n}\n")).collect();
    // Words with hyphens are kept whole and in parts, and Korean ones without their
    // particle as well. This takes the most room for its length.
    let letter = |n: u32| char::from_u32(0xAC00 + n % 11_000).unwrap();
    let korean: String = (0..60_000)
        .map(|n| {
            let (a, b) = (letter(n), letter(n / 11_000 + 1));
            format!("{a}{b}{}나를-{a}{b}{}다를 ", letter(n * 7), letter(n * 13))
        })
        .collect();
    assert!(digits.len() > 1 << 20 && korean.len() > 1 << 20);
    let long = [said("seq", 1, digits.clone()), said("words", 2, korean)];
    let mut first = batch(1, long.to_vec(), vec![]);
    view.apply(&owner, &first).await.unwrap();
    let next = said("next", 3, "The lantern is lit.".into());
    first = batch(2, vec![next.clone()], vec![]);
    view.apply(&owner, &first).await.unwrap();
    let lantern = found(&view, &owner, "lantern").await;
    assert_eq!(lantern, [Item::Said(next.source)]);
    let seq = long[0].source.clone();
    assert_eq!(
        found(&view, &owner, "4711").await,
        [Item::Said(seq.clone())]
    );
    // Only the search is cut. The text is whole.
    assert_eq!(view.lines(&owner, &[seq], 0).await.unwrap()[0].text, digits);
}

/// A claim written before the title had a bound is still in the journal.
#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn a_name_as_long_as_an_address_is_indexed_and_found() {
    let view = PgView::new(pool(), 2).await.unwrap();
    let owner = Owner::new("p", "address", "a").unwrap();
    view.clear(&owner).await.unwrap();
    // Random enough that compression does not make it fit.
    let mut state = 7_u64;
    let query: String = (0..8_000)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            char::from(b'0' + (state >> 60) as u8 % 10 + 49 * u8::from(state >> 59 & 1 == 1))
        })
        .collect();
    let address = format!("Seen at https://example.com/?q={query}");
    let told = claim("The ferry leaves at nine.", &address);
    view.apply(&owner, &batch(1, vec![], vec![(1, told)]))
        .await
        .unwrap();
    let names = [address];
    let linked = view.by_links(&owner, &[], &names, Scope::default(), 9);
    assert_eq!(linked.await.unwrap()[0].item, Item::Claim(1));
    // A page is called by the start of its title. The cut can fall behind a space or
    // within a particle, and the whole title still finds it.
    let titles = [
        format!("  {} suffix", "a".repeat(127)),
        format!("{}한테", "역".repeat(127)),
    ];
    for (record, title) in (2..).zip(titles) {
        let start: String = title.trim().chars().take(128).collect();
        let told = claim("The quay is closed.", start.trim_end());
        let next = batch(record, vec![], vec![(record, told)]);
        view.apply(&owner, &next).await.unwrap();
        for name in [title, start] {
            let names = [name];
            let linked = view.by_links(&owner, &[], &names, Scope::default(), 9);
            assert_eq!(linked.await.unwrap()[0].item, Item::Claim(record));
        }
    }
}

/// Recall drops a search at its deadline. PostgreSQL would go on with it, and the next
/// one on the same connection would wait for both.
#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn a_search_that_was_given_up_holds_up_nobody() {
    let config: tokio_postgres::Config = std::env::var("DATABASE_URL").unwrap().parse().unwrap();
    let one = Pool::builder(Manager::new(config, NoTls)).max_size(1);
    let view = PgView::new(one.build().unwrap(), 2).await.unwrap();
    let owner = Owner::new("p", "given-up", "a").unwrap();
    view.clear(&owner).await.unwrap();
    let mut other = pool().get().await.unwrap();
    let lock = other.transaction().await.unwrap();
    lock.batch_execute("LOCK TABLE psyche_atropos.docs IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let waiting = "SELECT count(*) FROM pg_locks
        WHERE relation='psyche_atropos.docs'::regclass AND NOT granted";
    let search = view.by_words(&owner, "harbor", Scope::default(), 9);
    let begun = async {
        while lock.query_one(waiting, &[]).await.unwrap().get::<_, i64>(0) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        _ = search => panic!("the table is locked"),
        () = begun => {}
    }
    // This reads another table, so only the abandoned search could hold it up.
    let mark = tokio::time::timeout(Duration::from_secs(5), view.mark(&owner)).await;
    assert_eq!(mark.expect("held up").unwrap(), Mark::default());
    let stopped = async {
        while lock.query_one(waiting, &[]).await.unwrap().get::<_, i64>(0) > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let stopped = tokio::time::timeout(Duration::from_secs(5), stopped).await;
    stopped.expect("PostgreSQL still works on the search");
    lock.rollback().await.unwrap();
    assert!(found(&view, &owner, "harbor").await.is_empty());
}

/// A short question that touches something long which was pasted once. Every word of it
/// used to be searched, in a memory of thousands of lines.
#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn a_short_question_about_a_long_paste_is_answered_in_time() {
    let view = PgView::new(pool(), 2).await.unwrap();
    let owner = Owner::new("p", "paste", "a").unwrap();
    view.clear(&owner).await.unwrap();
    let words = |from: u64, count: u64| -> String {
        let word = |n| format!("w{} ", (n * 7_919) % 3_000);
        (from..from + count).map(word).collect()
    };
    let mut lines: Vec<_> = (0..6_000)
        .map(|n| {
            let mut line = said(&format!("line-{n}"), n % 50, words(n * 31, 40));
            line.session = format!("session-{}", n / 50);
            line
        })
        .collect();
    let paste = format!("The lantern report. {}", words(1, 2_800));
    assert!(paste.len() > 15_000);
    lines.push(said("paste", 6_000, paste));
    view.apply(&owner, &batch(1, lines, vec![])).await.unwrap();
    // As autovacuum does after so many new rows.
    let db = pool().get().await.unwrap();
    db.batch_execute("VACUUM ANALYZE psyche_atropos.docs")
        .await
        .unwrap();
    let query = Query::new(&owner, "Where is the lantern report?", Moment(2));
    let begun = std::time::Instant::now();
    let found = recall(&view, &query).await.unwrap();
    eprintln!("{:?} {:?}", begun.elapsed(), found.ranking.paths);
    assert!(found.note.is_some());
    assert_eq!(found.ranking.late(), 0, "{:?}", found.ranking.paths);
}
