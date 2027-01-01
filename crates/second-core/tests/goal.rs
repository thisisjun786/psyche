// SPDX-License-Identifier: AGPL-3.0-only
//! The harbour joins the two modules that never meet: Themis gives a method and
//! the cards of a map, and Daedalus keeps the steps and their evidence.
use psys_harness::{
    Assignment, Blocker, Book, Ending, Envelope, Fault, Input, Ledger, Method, Outcome, Plan,
    PlanError, Refusal, Reports, Route, Slot, State, Step, Target, Verdict, Why, digest,
};
use psys_method::design_map::{Checkout, DesignMap, Error, Proof, Status};
use psys_method::kit::{Evidence, Judgment, Scenario};
use psys_method::{Asset, Library, Package, Publisher};
use psys_outlets::commit::Commit;
use psys_runtime::drive::seat::FileSeat;
use psys_types::{At, Owner};
use std::{collections::BTreeMap, fs, io, path::Path, sync::Arc};

const NOW: At = At(1_000);
const DRAFT: &str = "berths/assign-by-draft";
const LIST: &str = "berths/waiting-list";

const PAGE: &str = "---\nname: letter\ndescription: Write a letter from prices\n---\nAsk first.";
const STEPS: &str = r#"
steps:
  - id: research
    task: List the prices
    gives:
      - name: prices
        fields: [item, source]
  - id: write
    task: Write the letter
    needs: [research]
    gives:
      - name: letter
    done_when: ["The total matches the table (test)"]
  - id: proofread
    task: Look for typing errors
    needs: [write]
    optional: true
    done_when: ["No typing errors are left"]
  - id: file
    task: Put the letter in the folder
    needs: [write, proofread]
    done_when: ["The folder holds the letter (file)"]
"#;

/// The steps come from a pinned method, and the harbour adds only the goal.
fn letter() -> Ledger {
    let files = [("SKILL.md", PAGE), ("steps.yaml", STEPS)]
        .map(|(name, text)| (name.to_owned(), Asset::from(text.as_bytes().to_vec())));
    let mut methods = Library::default();
    let package = Package::index("letter", files.into()).unwrap();
    methods.install(Publisher::Team, package).unwrap();
    let plan = Plan {
        envelope: Envelope::new(
            Route::method(Method::Write, Some(Target::Document)),
            "Tell the harbour what the repairs cost",
        ),
        cards: vec![],
        steps: methods.select("desk", "letter").unwrap().steps().unwrap(),
    };
    Ledger::new(plan).unwrap()
}

fn step(ledger: &Ledger, id: &str) -> Step {
    let steps = &ledger.plan().steps;
    steps.iter().find(|step| step.id == id).unwrap().clone()
}

fn same(input: &Input) -> Option<String> {
    Some(input.digest.clone())
}

fn run(ledger: &mut Ledger, id: &str, reports: Reports) -> (Assignment, Outcome) {
    let assignment = ledger.start(id, same).unwrap();
    let outcome = ledger.end(id, assignment.attempt, Ending::Done, reports);
    (assignment, outcome.unwrap())
}

const PRICES: &str = r#"[{"item": "rope", "source": "list 7"}]"#;

fn prices(ledger: &Ledger, text: &str) -> Reports {
    Reports {
        handed: vec![step(ledger, "research").gives[0].inspect(text.as_bytes())],
        said: Some("It took me a long talk with the chandler.".into()),
        ..Reports::default()
    }
}

fn written(ledger: &Ledger, passed: bool) -> Reports {
    let write = step(ledger, "write");
    Reports {
        handed: vec![write.gives[0].inspect(b"Dear harbour")],
        findings: vec![write.criteria[0].tested(passed, "run 12")],
        said: None,
    }
}

fn filed(ledger: &Ledger) -> Reports {
    Reports {
        findings: vec![step(ledger, "file").criteria[0].file(Some(b"Dear harbour"))],
        ..Reports::default()
    }
}

#[test]
fn a_method_whose_steps_are_all_done_is_asked_for_nothing_extra() {
    let mut ledger = letter();
    let mut asked = Vec::new();
    while let Some(id) = ledger.ready().first().map(ToString::to_string) {
        let reports = match id.as_str() {
            "research" => prices(&ledger, PRICES),
            "write" => written(&ledger, true),
            "proofread" => Reports {
                findings: vec![step(&ledger, &id).criteria[0].met("reader 2")],
                ..Reports::default()
            },
            _ => filed(&ledger),
        };
        assert_eq!(run(&mut ledger, &id, reports).1, Outcome::Done);
        asked.push(id);
    }
    assert_eq!(asked, ["research", "write", "proofread", "file"]);
    let standing = ledger.standing();
    assert!(standing.can_be_accepted() && standing.skipped.is_empty());
    // The plan, and one start and one end for each step. Nothing else happened.
    assert_eq!(ledger.events().len(), 1 + 2 * asked.len());
}

#[test]
fn the_method_says_which_step_may_be_left_out() {
    let mut ledger = letter();
    let fresh = ledger.clone();
    let reports = prices(&ledger, PRICES);
    run(&mut ledger, "research", reports);
    let reports = written(&ledger, true);
    run(&mut ledger, "write", reports);
    let mut told = ledger.clone();
    told.skip("proofread", "the clerk reads it anyway").unwrap();
    // The worker says nothing about what it left out.
    let silent = run(&mut ledger, "proofread", Reports::default()).1;
    assert_eq!(silent, Outcome::Skipped(Why::NoEvidence));
    for (mut ledger, why) in [
        (told, Why::Reason("the clerk reads it anyway".into())),
        (ledger, Why::NoEvidence),
    ] {
        let reports = filed(&ledger);
        let (assignment, outcome) = run(&mut ledger, "file", reports);
        assert_eq!(
            (assignment.absent, outcome),
            (vec!["proofread".into()], Outcome::Done)
        );
        let standing = ledger.standing();
        assert!(standing.can_be_accepted());
        assert_eq!(standing.skipped, [("proofread".into(), why)]);
    }

    // A reason opens no required step, and silence opens none either.
    let mut told = fresh.clone();
    told.skip("research", "I know the prices").unwrap();
    let mut silent = fresh;
    let claim = Reports {
        said: Some("Done!".into()),
        ..Reports::default()
    };
    run(&mut silent, "research", claim);
    for ledger in [told, silent] {
        assert!(ledger.ready().is_empty());
        let standing = ledger.standing();
        assert!(!standing.can_be_accepted());
        assert_eq!(standing.skipped.len(), 1);
        assert!(matches!(
            &standing.blockers[0],
            Blocker::Step { step, state: State::Skipped(_) } if step == "research"
        ));
    }
}

#[test]
fn the_next_step_gets_what_the_method_names_and_not_the_talk() {
    let mut ledger = letter();
    let gap = prices(&ledger, r#"[{"item": "rope", "source": ""}]"#);
    let Outcome::Failed(faults) = run(&mut ledger, "research", gap).1 else {
        panic!("a gap passed");
    };
    assert_eq!(faults.len(), 1);
    assert_eq!(faults[0].to_string(), "prices: source in row 1");
    let refused = ledger.start("write", same).unwrap_err();
    assert_eq!(refused, Refusal::NotReady("write".into()));

    ledger.again("research").unwrap();
    let reports = prices(&ledger, PRICES);
    run(&mut ledger, "research", reports);
    let reports = written(&ledger, false);
    let (assignment, outcome) = run(&mut ledger, "write", reports);
    let input = Input {
        step: "research".into(),
        name: "prices".into(),
        digest: digest(PRICES.as_bytes()),
    };
    assert_eq!(assignment.inputs, [input]);
    let ask = psys_harness::Ask::new(Route::method(Method::Write, None));
    let text = ledger.slice(&assignment, ask).unwrap().text();
    assert!(text.contains(&digest(PRICES.as_bytes())), "{text}");
    for talk in ["chandler", "rope"] {
        assert!(!text.contains(talk), "{text}");
    }

    // The form was right and the content was not, and both are on record.
    let line = "The total matches the table (test)";
    assert_eq!(outcome, Outcome::Failed(vec![Fault::NotMet(line.into())]));
    let kept = ledger.reports("write").unwrap();
    assert!(kept.handed[0].gaps.is_empty());
    assert_eq!(kept.findings[0].verdict, Verdict::NotMet);
}

/// The map of an unrelated product, in a folder of its own.
struct Folder(tempfile::TempDir);

impl Folder {
    fn new() -> Self {
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../method/tests/design_map");
        let root = tempfile::tempdir().unwrap();
        for folder in [
            ".design-map/evidence",
            "crates/berths",
            "crates/tides",
            "crates/notes",
            "apps/desk",
            "docs",
        ] {
            fs::create_dir_all(root.path().join(folder)).unwrap();
        }
        for name in ["map.json", "decisions.json", "evidence/tide-tables.json"] {
            let to = root.path().join(".design-map").join(name);
            fs::copy(from.join(name), to).unwrap();
        }
        fs::copy(from.join("workspace.txt"), root.path().join("Cargo.toml")).unwrap();
        for member in ["berths", "tides"] {
            fs::write(
                root.path().join("crates").join(member).join("Cargo.toml"),
                "",
            )
            .unwrap();
        }
        Self(root)
    }

    fn map(&self) -> DesignMap {
        DesignMap::load(self).unwrap()
    }

    fn seat(&self) -> Arc<dyn Commit> {
        Arc::new(FileSeat::open(self.0.path().join("seat")).unwrap())
    }
}

impl Checkout for Folder {
    fn read(&self, path: &str) -> io::Result<Option<String>> {
        match fs::read_to_string(self.0.path().join(path)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            read => read.map(Some),
        }
    }
    fn exists(&self, path: &str) -> bool {
        self.0.path().join(path).exists()
    }
    fn list(&self, path: &str) -> io::Result<Vec<String>> {
        let Ok(names) = fs::read_dir(self.0.path().join(path)) else {
            return Ok(Vec::new());
        };
        let name = |entry: io::Result<fs::DirEntry>| entry.map(|e| e.file_name());
        let names = names.map(|entry| Ok(name(entry)?.to_string_lossy().into_owned()));
        names.collect()
    }
}

fn owner() -> Owner {
    Owner::new("harbour", "keeper", "log").unwrap()
}

/// A goal over both berth cards with a step for each card in `steps`.
fn goal(map: &DesignMap, steps: &[&str]) -> Plan {
    let cards = map.cards(&[DRAFT, LIST]).unwrap();
    let step = |id: &&str| {
        let card = cards.iter().find(|card| card.id == **id).unwrap();
        let step = Step::new(id, "Build what the card asks for").card(id);
        let step = step.gives(Slot::file("change"));
        card.done_when
            .iter()
            .fold(step, |step, line| step.done_when(line))
    };
    Plan {
        envelope: Envelope::new(Route::method(Method::Change, None), "Open the new quay"),
        steps: steps.iter().map(step).collect(),
        cards: cards.clone(),
    }
}

#[test]
fn a_card_that_is_on_no_map_or_in_no_step_is_named_before_the_start() {
    let map = Folder::new().map();
    let unknown = map
        .cards(&["berths/none", DRAFT, "tides/none"])
        .unwrap_err();
    assert!(matches!(unknown, Error::UnknownItem(names) if names == "berths/none, tides/none"));
    let missing = PlanError::Cards(vec![LIST.into()]);
    let refused = Ledger::new(goal(&map, &[DRAFT])).unwrap_err();
    assert_eq!(refused, Refusal::Plan(missing));
    assert!(Ledger::new(goal(&map, &[DRAFT, LIST])).is_ok());
}

#[tokio::test]
async fn a_goal_goes_on_in_another_session_and_stays_open_until_the_core_accepts_it() {
    let folder = Folder::new();
    let map = folder.map();
    let plan = goal(&map, &[DRAFT, LIST]);
    let state = |map: &DesignMap, id: &str| map.item(id).ok().map(|item| item.status);
    let mut book = Book::begin(folder.seat(), owner(), "quay", plan, NOW)
        .await
        .unwrap();
    for id in [DRAFT, LIST] {
        let step = step(book.ledger(), id);
        let reports = Reports {
            handed: vec![step.gives[0].inspect(b"patch")],
            findings: step
                .criteria
                .iter()
                .map(|c| c.tested(true, "run 3"))
                .collect(),
            said: None,
        };
        let change = book.change(NOW, |ledger| {
            let attempt = ledger.start(id, same)?.attempt;
            ledger.end(id, attempt, Ending::Done, reports)
        });
        assert_eq!(change.await.unwrap(), Outcome::Done);
        // Another session reads the same progress and the same evidence.
        let other = Book::open(folder.seat(), owner(), "quay").await.unwrap();
        let (one, two) = (book.ledger(), other.ledger());
        assert_eq!(one.states(), two.states());
        assert_eq!(one.cards(), two.cards());
        assert_eq!(one.reports(id), two.reports(id));
        assert_eq!(one.standing(), two.standing());
        book = other;
    }

    // Everything is proved. That alone closes nothing, here or on the map.
    let ledger = book.ledger();
    assert!(ledger.standing().can_be_accepted());
    let board = ledger.board(|id| state(&folder.map(), id));
    assert!(board.iter().all(|(card, _)| card.proved()));
    let states: Vec<_> = board.iter().map(|(_, state)| *state).collect();
    assert_eq!(states, [Some(Status::Shallow), Some(Status::Planned)]);
    assert!(
        ledger.clone().again(DRAFT).is_ok(),
        "the goal is still open"
    );

    // The core accepts one card, and both places show it from then on.
    let done = &map.item(DRAFT).unwrap().done_when;
    let evidence = Evidence {
        kit_id: DRAFT,
        scenario: Scenario {
            domain: "harbor",
            kind: "design-map",
        },
        artifacts: BTreeMap::new(),
        judgments: done
            .iter()
            .map(|c| (c.as_str(), Judgment::Passed))
            .collect(),
    };
    let proof = Proof {
        commit: "4567def".into(),
        checked_at: "2026-02-20".into(),
        evidence: "run 3".into(),
    };
    let tracked = map.link_issue(&folder, DRAFT, 31).unwrap();
    let next = tracked
        .verify(&folder, DRAFT, &evidence, &proof, None)
        .unwrap();
    let path = folder.0.path().join(".design-map/map.json");
    fs::write(path, next.map_json()).unwrap();
    let book = Book::open(folder.seat(), owner(), "quay").await.unwrap();
    let now = folder.map();
    let board = book.ledger().board(|id| state(&now, id));
    for (card, shown) in &board {
        assert_eq!(*shown, state(&now, &card.id), "{}", card.id);
    }
    assert_eq!(board[0].1, Some(Status::Verified));
    assert_eq!(board[1].1, Some(Status::Planned));
}
