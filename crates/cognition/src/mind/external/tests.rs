// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    engine::Engine,
    recall::{MemoryView, Query, recall},
    workspace::{Workspace, WorkspaceScope, Workspaces},
};
use psys_outlets::{
    Cancel,
    run::{Todo, Worker},
    seat_test::block,
};
use std::path::PathBuf;

mod arrivals;
mod documents;

#[allow(dead_code)]
mod seat {
    include!("../../moirai/seat.rs");
}

mod crash {
    pub fn pause(_: &std::path::Path) -> ! {
        unreachable!()
    }
}

const MONDAY: &str = "The ferry to Oslo leaves on Monday.";
const TUESDAY: &str = "The ferry to Oslo leaves on Tuesday.";
const BERTH: &str = "The ferry uses berth 4.";
const DAY: u64 = 86_400_000;

struct Talks;
impl Past for Talks {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async { Ok(vec![(source("run"), At(5 * DAY))]) })
    }
    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        wanted: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        let line = Line {
            source: source("hello"),
            of: None,
            at: At(5 * DAY),
            utc_offset_min: None,
            what: What::Said {
                by: By::Person,
                text: "Good morning.".into(),
            },
        };
        let found = (wanted.id == "run").then(|| Stretch {
            source: source("run"),
            session: "talk".into(),
            lines: vec![line],
        });
        Box::pin(async { Ok(found) })
    }
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

fn owner() -> Owner {
    Owner::new("app", "Ada", "agent").unwrap()
}

struct Fixture {
    dir: PathBuf,
    seat: Arc<seat::Seat>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).unwrap();
    }
}

fn version(number: u64, day: u64, facts: &[(&str, Option<&str>)], ended: &[&str]) -> Version {
    Version {
        from: Provenance::person(SourceKind::Document),
        root: source("external/ferry"),
        source: source(&format!("external/ferry/{number}")),
        address: "docs/ferry.md".into(),
        title: "ferry.md".into(),
        at: At(day * DAY),
        workspace: "harbor".into(),
        facts: facts
            .iter()
            .map(|(quote, replaces)| Fact {
                quote: (*quote).into(),
                replaces: replaces.map(Into::into),
            })
            .collect(),
        ended: ended.iter().map(|quote| (*quote).into()).collect(),
    }
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("external-{}", uuid::Uuid::new_v4()));
        let seat = Arc::new(seat::Seat::open(&dir));
        block(seat.start(NAME)).unwrap();
        Self { dir, seat }
    }

    /// Each call is a process of its own.
    fn promote(&self, version: &Version) -> bool {
        let originals = Originals::new(self.seat.clone());
        block(originals.promote(&owner(), version, At(9 * DAY))).unwrap()
    }

    fn engine(&self) -> (Engine, Arc<MemoryView>) {
        let past = WithOriginals {
            talks: Arc::new(Talks),
            originals: Arc::new(Originals::new(self.seat.clone())),
        };
        let view = Arc::new(MemoryView::default());
        let engine = Engine::new(self.seat.clone(), Arc::new(past), view.clone(), "m".into());
        block(engine.follow(&owner(), &Cancel::default())).unwrap();
        (engine, view)
    }

    /// Every claim that nothing took the place of.
    fn current(&self) -> Vec<String> {
        let (_, view) = self.engine();
        let edits = crate::mind::edit::Edits(self.seat.clone());
        let listing = block(edits.list(&owner(), &*view, 0)).unwrap().claims;
        let current = listing.into_iter().filter(|k| k.replaced_by.is_none());
        current.map(|k| k.claim.text).collect()
    }

    fn ask(&self, question: &str) -> String {
        self.ask_about(question, None)
    }

    /// `day` is the one that the question names.
    fn ask_about(&self, question: &str, day: Option<u64>) -> String {
        let owner = owner();
        let (_, view) = self.engine();
        let at = |day: u64| Moment(i64::try_from(day * DAY).unwrap());
        let mut query = Query::new(&owner, question, at(9));
        query.scope.within = day.map(|day| Span {
            from: Some(at(day)),
            to: Some(at(day + 1)),
        });
        let note = block(recall(&*view, &query)).unwrap().note;
        note.map(|note| note.text).unwrap_or_default()
    }

    fn rows(&self) -> Vec<Record> {
        use psys_outlets::commit::RecordReader;
        block(self.seat.read(NAME, &owner(), 0, 1000)).unwrap()
    }

    fn forget(&self, id: &str) {
        self.seat.withdraw(id).unwrap();
    }
}

#[test]
fn a_memory_rests_on_the_original_and_tells_where_it_is() {
    let f = Fixture::new();
    let first = version(1, 1, &[(MONDAY, None), (BERTH, None)], &[]);
    assert!(f.promote(&first));
    let count = f.rows().len();
    assert!(f.promote(&first));
    assert_eq!(f.rows().len(), count);
    for row in f.rows() {
        let from: Vec<_> = row
            .proposal
            .made_from
            .iter()
            .map(|s| s.id.as_str())
            .collect();
        assert!(
            from.iter().all(|id| id.starts_with("external/ferry")),
            "{from:?}"
        );
        assert!(!from.is_empty());
        if row.proposal.kind == kind::CLAIM {
            let claim: Claim = serde_json::from_str(&row.proposal.body.0).unwrap();
            assert_eq!(claim.kind, Kind::Hearsay);
            assert_eq!(claim.origin.as_deref(), Some("docs/ferry.md"));
            assert!(!claim.fiction);
        }
    }
    let note = f.ask("Which berth does the ferry use?");
    assert!(
        note.contains(BERTH) && note.contains("docs/ferry.md"),
        "{note}"
    );
    // Its words are settled. Only the conversation is left to read.
    let (engine, _) = f.engine();
    let Some(Todo::Ask(_, runs)) = block(engine.next(&owner(), At(9 * DAY))).unwrap() else {
        panic!("the conversation is still unread")
    };
    assert!(runs.iter().all(|run| !run.input.contains("berth")));
}

#[test]
fn a_change_answers_for_now_and_keeps_what_was_true_then() {
    let f = Fixture::new();
    f.promote(&version(1, 1, &[(MONDAY, None), (BERTH, None)], &[]));
    f.promote(&version(2, 3, &[(TUESDAY, Some(MONDAY))], &[BERTH]));
    let (_, view) = f.engine();
    let edits = crate::mind::edit::Edits(f.seat.clone());
    let listing = block(edits.list(&owner(), &*view, 0)).unwrap().claims;
    let current: Vec<_> = listing.iter().filter(|k| k.replaced_by.is_none()).collect();
    let current: Vec<_> = current.iter().map(|k| k.claim.text.as_str()).collect();
    assert_eq!(
        current,
        [TUESDAY, "ferry.md no longer says: The ferry uses berth 4."]
    );

    let question = "When does the ferry to Oslo leave?";
    let now = f.ask(question);
    let current = format!("\"hearsay\":\"{TUESDAY}\",\"origin\":\"docs/ferry.md\"");
    assert!(now.contains(&current), "{now}");
    assert!(
        now.contains("\"since\":\"1970-01-04\",\"change\":\"changed\""),
        "{now}"
    );
    // A question about the time before finds what held then, and until when.
    let then = f.ask_about(question, Some(2));
    let then: serde_json::Value = serde_json::from_str(&then).unwrap();
    let before = &then["memory_data"][0][0]["before"];
    assert_eq!(
        (&before["text"], &before["until"]),
        (&MONDAY.into(), &"1970-01-04".into())
    );
}

const FRIDAY: &str = "The ferry to Oslo leaves on Friday.";

/// Each space counts for itself.
fn of(space: &str, mut version: Version) -> Version {
    let id = &version.source.id;
    version.source.id = id.replace("ferry/", &format!("ferry/{space}/"));
    version
}

#[test]
fn two_spaces_that_watch_one_original_end_up_with_one_answer() {
    let f = Fixture::new();
    f.promote(&of("a", version(1, 1, &[(MONDAY, None)], &[])));
    f.promote(&of("a", version(2, 3, &[(TUESDAY, Some(MONDAY))], &[])));
    f.promote(&of("a", version(3, 5, &[(FRIDAY, Some(TUESDAY))], &[])));
    f.promote(&of("b", version(1, 3, &[(TUESDAY, None)], &[])));
    // The slow space may stop here. What it told is history at once.
    assert_eq!(f.current(), [FRIDAY]);
    f.promote(&of("b", version(2, 5, &[(FRIDAY, Some(TUESDAY))], &[])));
    assert_eq!(f.current(), [FRIDAY]);
    // Text that only one of them met under this number is not lost.
    f.promote(&of("b", version(3, 6, &[(BERTH, None)], &[])));
    assert_eq!(f.current(), [FRIDAY, BERTH]);
    f.forget("external/ferry");
    assert!(f.rows().is_empty());
}

#[test]
fn a_slow_space_never_undoes_what_a_faster_one_saw() {
    // The faster one skipped Tuesday.
    let f = Fixture::new();
    f.promote(&of("a", version(1, 1, &[(MONDAY, None)], &[])));
    f.promote(&of("a", version(2, 5, &[(FRIDAY, Some(MONDAY))], &[])));
    f.promote(&of("b", version(1, 1, &[(MONDAY, None)], &[])));
    assert_eq!(f.current(), [FRIDAY]);
    f.promote(&of("b", version(2, 3, &[(TUESDAY, Some(MONDAY))], &[])));
    assert_eq!(f.current(), [FRIDAY]);

    // It saw Monday come back.
    let f = Fixture::new();
    f.promote(&of("a", version(1, 1, &[(MONDAY, None)], &[])));
    f.promote(&of("a", version(2, 3, &[(TUESDAY, Some(MONDAY))], &[])));
    f.promote(&of("a", version(3, 5, &[(MONDAY, Some(TUESDAY))], &[])));
    f.promote(&of("b", version(1, 1, &[(MONDAY, None)], &[])));
    f.promote(&of("b", version(2, 3, &[(TUESDAY, Some(MONDAY))], &[])));
    f.promote(&of("b", version(3, 4, &[], &[TUESDAY, MONDAY])));
    assert_eq!(f.current(), [MONDAY]);

    // It saw the line go.
    let f = Fixture::new();
    f.promote(&of("a", version(1, 1, &[(BERTH, None)], &[])));
    f.promote(&of("a", version(2, 5, &[], &[BERTH])));
    f.promote(&of("b", version(1, 1, &[(BERTH, None)], &[])));
    assert!(!f.current().contains(&BERTH.to_owned()));
}

#[test]
fn a_link_that_was_cut_off_is_finished_by_the_next_try() {
    let f = Fixture::new();
    f.promote(&version(1, 1, &[(MONDAY, None)], &[]));
    let second = version(2, 3, &[(TUESDAY, Some(MONDAY))], &[]);
    let originals = Originals::new(f.seat.clone());
    // Only the first of both steps was written.
    let state = block(originals.state(&owner())).unwrap();
    let (basis, proposals) = Originals::words(&state, &second, At(4 * DAY)).unwrap();
    let step = Step {
        engine: NAME.into(),
        owner: owner(),
        key: StepKey(words_key(&second.source)),
        basis,
        seen: None,
    };
    let Claimed::Yours(claim) = block(f.seat.claim(step, At(4), 10, 3)).unwrap() else {
        panic!()
    };
    block(f.seat.commit(claim, proposals)).unwrap();
    let verdicts = || {
        let rows = f.rows().into_iter();
        rows.filter(|r| r.proposal.kind == kind::VERDICT).count()
    };
    assert_eq!(verdicts(), 0);
    assert!(f.promote(&second));
    assert!(f.promote(&second));
    assert_eq!(verdicts(), 1);
}

#[test]
fn forgetting_the_original_takes_every_memory_of_it_and_nothing_else() {
    let f = Fixture::new();
    f.promote(&version(1, 1, &[(MONDAY, None), (BERTH, None)], &[]));
    f.promote(&version(2, 3, &[(TUESDAY, Some(MONDAY))], &[BERTH]));
    for id in ["external/ferry", "external/ferry/1", "external/ferry/2"] {
        f.forget(id);
    }
    assert!(f.rows().is_empty(), "{:?}", f.rows());
    assert_eq!(f.ask("When does the ferry to Oslo leave?"), "");
    assert!(f.ask("Good morning.").contains("Good morning."));
    // Neither an old version nor a new one brings it back.
    assert!(!f.promote(&version(3, 4, &[(TUESDAY, None)], &[])));
    assert!(f.rows().is_empty());
}

struct Folders(Originals);
impl Workspaces for Folders {
    fn of<'a>(
        &'a self,
        owner: &'a Owner,
        lines: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Option<Workspace>>, Unsure>> {
        Box::pin(async move {
            let mut all = vec![];
            for line in lines {
                let id = self.0.workspace(owner, line).await?;
                all.push(id.and_then(Workspace::from_id));
            }
            Ok(all)
        })
    }
}

#[test]
fn a_memory_of_one_project_stays_in_that_project() {
    let f = Fixture::new();
    f.promote(&version(1, 1, &[(BERTH, None)], &[]));
    for (here, found) in [("harbor", true), ("garden", false)] {
        let origins = Arc::new(Folders(Originals::new(f.seat.clone())));
        let scope = WorkspaceScope::new(Workspace::from_id(here).unwrap(), origins);
        let (_, view) = f.engine();
        let scoped = scope.view(view);
        let owner = owner();
        let query = Query::new(&owner, "Which berth does the ferry use?", Moment(9));
        let note = block(recall(&*scoped, &query)).unwrap().note;
        assert_eq!(
            note.is_some_and(|n| n.text.contains(BERTH)),
            found,
            "{here}"
        );
    }
}

/// The title of a page can be its whole address, and an index takes only so much.
#[test]
fn a_title_as_long_as_an_address_names_a_memory_by_its_start() {
    let fixture = Fixture::new();
    let title = format!("Seen at 항구.example/{}", "배".repeat(3_000));
    let mut first = version(1, 1, &[(MONDAY, None)], &[]);
    first.title.clone_from(&title);
    assert!(fixture.promote(&first));
    let mut second = version(2, 2, &[], &[MONDAY]);
    second.title = title.clone();
    assert!(fixture.promote(&second));
    let (_, view) = fixture.engine();
    let edits = crate::mind::edit::Edits(fixture.seat.clone());
    let claims = block(edits.list(&owner(), &*view, 0)).unwrap().claims;
    assert_eq!(claims.len(), 2);
    let start: String = title.chars().take(128).collect();
    for kept in claims {
        assert_eq!(kept.claim.about, [start.as_str()]);
        assert!(kept.claim.text.chars().count() < 256);
    }
}

/// The sentences that an agent put down before.
struct Own(&'static [&'static str]);

impl OwnWords for Own {
    fn among<'a>(
        &'a self,
        _: &'a Owner,
        version: &'a Version,
    ) -> BoxFuture<'a, Result<HashSet<String>, Unsure>> {
        let quotes = version.facts.iter().map(|fact| fact.quote.clone());
        let own = quotes.filter(|quote| self.0.contains(&quote.as_str()));
        let own = own.collect();
        Box::pin(async { Ok(own) })
    }
}

#[test]
fn an_address_makes_no_source_of_what_an_agent_guessed_and_people_are_quoted_as_before() {
    let f = Fixture::new();
    let originals = Originals::new(f.seat.clone()).with_own_words(Arc::new(Own(&[BERTH])));
    let promote = |version: &Version| {
        let owner = owner();
        let done = originals.promote(&owner, version, At(9 * DAY));
        block(done).unwrap()
    };
    let facts = [(MONDAY, None), (BERTH, None)];
    // The whole document is an agent's, it belongs to a space that only supposes, or it is a
    // record that an engine made. None of that is an outside source.
    let whole = version(1, 1, &facts, &[]);
    let agent = Author::Agent("mara".into());
    for from in [
        Provenance {
            author: agent.clone(),
            ..whole.from.clone()
        },
        Provenance {
            real: false,
            ..whole.from.clone()
        },
        Provenance {
            real: false,
            ..Provenance::person(SourceKind::Published)
        },
    ] {
        let refused = Version {
            from,
            ..whole.clone()
        };
        assert!(!promote(&refused));
    }
    for made in [
        Version {
            root: source("record:7"),
            ..whole.clone()
        },
        Version {
            source: source("record:7"),
            ..whole.clone()
        },
    ] {
        assert!(!promote(&made));
    }
    assert!(f.rows().is_empty());
    // A person wrote the document and an agent added one sentence to it.
    assert!(promote(&whole));
    assert_eq!(f.current(), [MONDAY]);
    // What the agent wrote over is gone, and its own words do not take the place.
    let over = version(2, 3, &[(BERTH, Some(MONDAY))], &[]);
    assert!(promote(&over));
    let current = f.current();
    assert!(!current.iter().any(|text| text == BERTH), "{current:?}");
    assert!(!current.iter().any(|text| text == MONDAY), "{current:?}");
}

#[test]
fn what_an_agent_published_says_whose_words_it_has() {
    let f = Fixture::new();
    let report = Version {
        from: Provenance {
            author: Author::Agent("mara".into()),
            ..Provenance::person(SourceKind::Published)
        },
        ..version(1, 1, &[(MONDAY, None)], &[])
    };
    assert!(f.promote(&report));
    let (_, view) = f.engine();
    let edits = crate::mind::edit::Edits(f.seat.clone());
    let listing = block(edits.list(&owner(), &*view, 0)).unwrap().claims;
    assert_eq!(listing[0].claim.kind, Kind::Hearsay);
    assert_eq!(
        listing[0].claim.about,
        ["ferry.md (written by the agent mara)"]
    );
    // Also if the title is too long to name a memory.
    let f = Fixture::new();
    let title = "배".repeat(3_000);
    assert!(f.promote(&Version { title, ..report }));
    let (_, view) = f.engine();
    let edits = crate::mind::edit::Edits(f.seat.clone());
    let listing = block(edits.list(&owner(), &*view, 0)).unwrap().claims;
    let about = &listing[0].claim.about[0];
    assert!(about.ends_with(" (written by the agent mara)"), "{about}");
    assert_eq!(about.chars().count(), 128);
}
