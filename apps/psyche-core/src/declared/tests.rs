// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::views::Views;
use psys_contract::core::{Behavior, MissedTime, Protocol as Way, Withdrawal};
use serde_json::json;

/// What an author writes in `product.yaml`, in JSON.
fn core(value: serde_json::Value) -> CoreDeclaration {
    serde_json::from_value(value).unwrap()
}

fn full() -> CoreDeclaration {
    core(json!({
        "engines":{"required":["lachesis"],"optional":["atropos","clotho"]},
        "behavior":["mood_and_closeness"],
        "rhythm":{"check_ins":[{"name":"morning","every_hours":24},{"name":"tide","every_hours":10}]},
        "spaces":[
            {"id":"village","reality":"fiction","protocol":"turns","missed_time":"once"},
            {"id":"desk","reality":"real","protocol":"blind_round","missed_time":"skip"},
            {"id":"attic","reality":"fiction","protocol":"draft_critique_revise","on":false,"missed_time":"each"}]
    }))
}

fn ids(declared: &Declared) -> Vec<String> {
    declared
        .spaces()
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect()
}

fn pair() -> Vec<String> {
    vec!["mara".into(), "reed".into()]
}

fn refused<T>(result: Result<T, Failure>) -> String {
    let Err(Failure(code, why)) = result else {
        panic!("was not refused")
    };
    assert_eq!(code, Exit::Config);
    why
}

#[test]
fn a_declaration_decides_which_engines_and_spaces_run() {
    let all = Declared::with(&full(), None, true, Switches::new()).unwrap();
    assert_eq!(all.engines().unwrap(), ["pieria", "moirai", "clotho"]);
    assert_eq!(ids(&all), ["village", "desk"]);

    // The person's switches win, for one space or for all fiction.
    let chosen = switches(Some("village=off, attic=on")).unwrap();
    let some = Declared::with(&full(), None, true, chosen).unwrap();
    assert_eq!(ids(&some), ["desk", "attic"]);
    let real = Declared::with(&full(), None, false, Switches::new()).unwrap();
    assert_eq!(ids(&real), ["desk"]);
    let unknown = switches(Some("harbor=off")).unwrap();
    let why = refused(Declared::with(&full(), None, true, unknown));
    assert!(why.contains("harbor"), "{why}");
    for wrong in ["village", "village=yes", "=,"] {
        refused(switches(Some(wrong)));
    }

    // Nothing else starts than what was named.
    let small = core(json!({"engines":{"required":["atropos"]}}));
    let small = Declared::with(&small, None, true, Switches::new()).unwrap();
    assert_eq!(small.engines().unwrap(), ["moirai"]);
    assert_eq!(ids(&small), [""; 0]);
}

#[test]
fn a_needed_engine_that_is_missing_stops_the_start() {
    let named = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    // Left out on purpose, an optional engine that nothing needs stays away.
    let chosen = named(&["pieria", "clotho"]);
    let without = Declared::with(&full(), Some(&chosen), true, Switches::new()).unwrap();
    assert_eq!(without.engines().unwrap(), ["pieria", "clotho"]);
    for (chosen, missing) in [
        (named(&["moirai", "clotho"]), "lachesis"),
        (named(&["pieria", "moirai"]), "clotho"),
        (named(&[]), "lachesis"),
    ] {
        let why = refused(Declared::with(
            &full(),
            Some(&chosen),
            true,
            Switches::new(),
        ));
        assert!(why.contains(missing), "{why}");
    }
    let other = core(json!({"engines":{"required":["harbor"]}}));
    let why = refused(Declared::with(&other, None, true, Switches::new()));
    assert!(why.contains("harbor"), "{why}");
}

#[tokio::test]
async fn a_space_is_opened_once_and_never_changes_what_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let seat = crate::seat::open(dir.path().join("seat")).unwrap();
    let home = crate::index::owner();
    let views = Views::memory();
    let declared = Declared::with(&full(), None, true, Switches::new()).unwrap();
    let known = async || {
        let known = declared.known(&seat, views.clotho.as_ref(), &home).await;
        known.unwrap()
    };
    assert!(known().await.is_empty());
    for space in &declared.spaces().unwrap() {
        let owner = owner(&space.id, &home).unwrap();
        for at in [1, 2] {
            open(&seat, space, &owner, At(at)).await.unwrap();
        }
        let rows = psys_outlets::commit::RecordReader::read(&seat, "clotho", &owner, 0, 9);
        assert_eq!(rows.await.unwrap().len(), 1, "{}", space.id);
    }
    let known = known().await;
    assert_eq!(known.len(), 2);
    declared.settle(&known).unwrap();

    let mut turned = full();
    turned.spaces[1].reality = Reality::Fiction;
    let turned = Declared::with(&turned, None, true, Switches::new()).unwrap();
    let why = refused(turned.settle(&known));
    assert!(why.contains("desk"), "{why}");
}

#[tokio::test]
async fn a_space_can_go_back_to_an_earlier_withdrawal_policy() {
    let dir = tempfile::tempdir().unwrap();
    let seat = crate::seat::open(dir.path().join("seat")).unwrap();
    let home = crate::index::owner();
    let views = Views::memory();
    let mut attic = full().spaces.into_iter().find(|s| s.id == "attic");
    let attic = attic.as_mut().unwrap();
    let owner = owner("attic", &home).unwrap();
    let policies = [
        Withdrawal::Keep,
        Withdrawal::RemoveDerived,
        Withdrawal::Keep,
    ];
    for (at, policy) in (1..).zip(policies) {
        attic.withdrawal = Some(policy);
        for _ in 0..2 {
            open(&seat, attic, &owner, At(at)).await.unwrap();
        }
        let rows = psys_outlets::commit::RecordReader::read(&seat, "clotho", &owner, 0, 9);
        assert_eq!(rows.await.unwrap().len() as u64, at);
        let view = views.clotho.as_ref();
        projection::sync(&seat, view, &owner).await.unwrap();
        let row = projection::space(view, &owner).await.unwrap().unwrap();
        let kept = row.withdrawal == canon::Withdrawal::Keep;
        assert_eq!(kept, policy == Withdrawal::Keep);
    }
}

#[test]
fn a_space_keeps_what_its_author_declared() {
    let of = |id: &str| {
        let core = full();
        core.spaces.iter().find(|s| s.id == id).unwrap().clone()
    };
    let desk = space(&of("desk"), 6).unwrap();
    assert_eq!(desk.protocol(), Protocol::BlindRound);
    assert_eq!(desk.withdrawal(), space::Withdrawal::RemoveDerived);
    assert_eq!(desk.missed(), Missed::Skip { after_ms: LATE_MS });
    let village = space(&of("village"), 6).unwrap();
    assert_eq!(village.protocol(), Protocol::Turns { limit: 6 });
    assert_eq!(village.withdrawal(), space::Withdrawal::Keep);
    assert_eq!(village.missed(), Missed::Once);
    let mut attic = of("attic");
    attic.withdrawal = Some(Withdrawal::RemoveDerived);
    assert_eq!(attic.protocol, Way::DraftCritiqueRevise);
    assert_eq!(attic.missed_time, MissedTime::Each);
    let attic = space(&attic, 6).unwrap();
    assert_eq!(attic.withdrawal(), space::Withdrawal::RemoveDerived);
    assert_eq!(attic.missed(), Missed::CatchUp);

    // A room of one is no room, and the village is always fiction.
    spaces::check(&full().spaces, &pair()).unwrap();
    assert!(refused(spaces::check(&full().spaces, &pair()[..1])).contains("desk"));
    let mut real = of("village");
    real.reality = Reality::Real;
    assert!(refused(spaces::check(&[real], &pair())).contains("fiction"));
    let mut forgetful = of("village");
    forgetful.withdrawal = Some(Withdrawal::RemoveDerived);
    assert!(refused(spaces::check(&[forgetful], &pair())).contains("keeps its events"));
}

#[test]
fn declared_check_ins_and_spaces_on_real_work_open_the_contact_room_and_nothing_else_does() {
    let room = contacts(&full()).unwrap();
    assert!(room.check_ins());
    let silent =
        core(json!({"engines":{"required":["lachesis"]},"behavior":["rules_and_intervention"]}));
    assert!(silent.behavior.contains(&Behavior::RulesAndIntervention));
    assert!(contacts(&silent).is_none());
    // News may come from watched work and from a room, and that opens no other contact.
    let mut watching = silent;
    watching.spaces = vec![full().spaces[1].clone()];
    assert_eq!(watching.spaces[0].reality, Reality::Real);
    assert!(!contacts(&watching).unwrap().check_ins());
    watching.spaces[0].protocol = Way::Observe;
    assert!(!contacts(&watching).unwrap().check_ins());
    watching.spaces[0].reality = Reality::Fiction;
    assert!(contacts(&watching).is_none());
}

/// A room that only supposes, stopped and started.
#[tokio::test]
async fn an_ended_space_says_so_until_it_opens_again_and_a_forgotten_one_never_does() {
    use crate::declared::standing::Standing;
    use canon::{Ending, Event, SpaceEnded};
    let dir = tempfile::tempdir().unwrap();
    let seat = crate::seat::open(dir.path().join("seat")).unwrap();
    let home = crate::index::owner();
    let lab = core(json!({"engines":{"required":["clotho"]},"spaces":[
        {"id":"lab","reality":"hypothetical","protocol":"blind_round","missed_time":"each"}]}))
    .spaces
    .remove(0);
    let owner = owner("lab", &home).unwrap();
    let standing = async || Standing::read(&seat, &owner).await.unwrap();
    open(&seat, &lab, &owner, At(1)).await.unwrap();
    assert_eq!(
        standing().await.reality(),
        Some(canon::Reality::Hypothetical)
    );
    assert!(!is_real(&seat, &owner).await.unwrap());

    let ended = |how| Event::SpaceEnded(SpaceEnded { how, matter: None });
    let end = async |how: Ending, at| {
        let holds = |known: &Standing| known.ended.is_some_and(|(_, known)| known == how);
        put(&seat, &owner, At(at), "ended", &ended(how), holds)
            .await
            .unwrap();
    };
    end(Ending::Stopped, 2).await;
    end(Ending::Stopped, 3).await;
    let stopped = standing().await;
    assert_eq!(stopped.ended.unwrap().1, Ending::Stopped);
    // Whoever opens it again starts it.
    for at in [4, 5] {
        open(&seat, &lab, &owner, At(at)).await.unwrap();
    }
    assert!(standing().await.ended.is_none());

    end(Ending::Forgotten, 6).await;
    let rows = psys_outlets::commit::RecordReader::read(&seat, "clotho", &owner, 0, 9);
    assert_eq!(rows.await.unwrap().len(), 4);
    assert_eq!(standing().await.ended.unwrap().1, Ending::Forgotten);
}

#[test]
fn what_hands_something_on_runs_first_and_a_model_belongs_to_somebody_here() {
    let linked = core(json!({"engines":{"required":["clotho"]},
        "spaces":[
            {"id":"lab","reality":"hypothetical","protocol":"turns","missed_time":"each",
                "models":{"mara":{"model":"one"}}},
            {"id":"desk","reality":"real","protocol":"turns","missed_time":"each"}],
        "links":[{"from":"desk","to":"lab","asks":"What if?"}]}));
    let declared = Declared::with(&linked, None, true, Switches::new()).unwrap();
    assert_eq!(ids(&declared), ["desk", "lab"]);
    assert_eq!(declared.links().len(), 1);
    let spaces = declared.spaces().unwrap();
    spaces::check(&spaces, &pair()).unwrap();
    let others = ["reed".to_owned(), "wren".to_owned()];
    assert!(refused(spaces::check(&spaces, &others)).contains("mara"));
}

/// Always has something to do in an hour.
struct Hourly;

impl psys_outlets::run::Worker for Hourly {
    fn name(&self) -> &'static str {
        "space/lab"
    }
    fn next<'a>(
        &'a self,
        _: &'a Owner,
        _: At,
    ) -> psys_outlets::BoxFuture<
        'a,
        Result<Option<psys_outlets::run::Todo>, psys_outlets::run::WorkerError>,
    > {
        Box::pin(async { Ok(None) })
    }
    fn wake_at<'a>(
        &'a self,
        _: &'a Owner,
        now: At,
    ) -> psys_outlets::BoxFuture<'a, Result<Option<At>, psys_outlets::run::WorkerError>> {
        Box::pin(async move { Ok(Some(At(now.0 + 3_600_000))) })
    }
    fn read(
        &self,
        _: &Step,
        _: &[psys_outlets::run::Asked<'_>],
    ) -> Result<Vec<psys_outlets::commit::Proposal>, psys_outlets::run::WorkerError> {
        unreachable!()
    }
    fn shorter(
        &self,
        _: &Step,
        _: &psys_outlets::run::Private,
    ) -> Option<psys_outlets::run::Private> {
        None
    }
    fn give_up(&self, _: &Step) -> Vec<psys_outlets::commit::Proposal> {
        vec![]
    }
}

#[tokio::test]
async fn a_stopped_space_looks_again_because_another_process_may_start_it() {
    use canon::{Ending, Event, SpaceEnded};
    use psys_outlets::run::Worker as _;
    let dir = tempfile::tempdir().unwrap();
    let seat = crate::seat::open(dir.path().join("seat")).unwrap();
    let seat: std::sync::Arc<dyn Commit> = std::sync::Arc::new(seat);
    let lab = full().spaces.remove(1);
    let owner = owner("desk", &crate::index::owner()).unwrap();
    open(seat.as_ref(), &lab, &owner, At(1)).await.unwrap();
    let gated = standing::Gated::new(Hourly, seat.clone(), owner.clone());
    let wake = async || gated.wake_at(&owner, At(10)).await.unwrap();
    assert_eq!(wake().await, Some(At(3_600_010)));
    let end = async |how| {
        let event = Event::SpaceEnded(SpaceEnded { how, matter: None });
        let holds = |known: &standing::Standing| known.ended.is_some_and(|(_, was)| was == how);
        let put = put(seat.as_ref(), &owner, At(2), "ended", &event, holds);
        put.await.unwrap();
    };
    end(Ending::Stopped).await;
    assert_eq!(wake().await, Some(At(10_010)));
    open(seat.as_ref(), &lab, &owner, At(3)).await.unwrap();
    assert_eq!(wake().await, Some(At(3_600_010)));
    end(Ending::Forgotten).await;
    assert_eq!(wake().await, None);
}

/// A conversation in which nobody says or judges anything.
struct Quiet;

impl psys_behavior::host::Host for Quiet {
    fn now(&self) -> At {
        At(1)
    }
    fn utc_offset_min(&self, _: At) -> Option<i32> {
        None
    }
    fn sleep(&self, _: u64) -> psys_outlets::BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

impl psys_behavior::host::Conversation for Quiet {
    fn parent(&self) -> Option<String> {
        None
    }
    fn latest(&self) -> Result<Option<psys_outlets::outlets::SourceRef>, String> {
        Ok(None)
    }
    fn notes(&self) -> Result<Vec<(String, psys_outlets::outlets::Note)>, String> {
        Ok(vec![])
    }
    fn moment(&self) -> Result<psys_behavior::host::Moment, &'static str> {
        Ok(Default::default())
    }
}

impl psys_behavior::host::Judges for Quiet {
    fn snapshot(
        &self,
        _: String,
        _: Vec<psys_outlets::outlets::SourceRef>,
    ) -> (
        psys_outlets::judgment::JudgmentScope,
        Box<dyn psys_outlets::judgment::JudgmentOutlet>,
    ) {
        unreachable!("nobody asks")
    }
    fn min_confidence(&self) -> f32 {
        1.0
    }
}

/// Hands on one cause each time.
struct Steady;

impl psys_world::space::Upstream for Steady {
    fn causes(
        &self,
        now: At,
    ) -> psys_outlets::BoxFuture<
        '_,
        Result<Vec<psys_world::space::Cause>, psys_outlets::run::WorkerError>,
    > {
        let cause = psys_world::space::Cause {
            passed: psys_world::space::Passed {
                id: "desk/move".into(),
                through: vec!["desk".into()],
            },
            at: now,
            about: "Do we leave?".into(),
            source: None,
            evidence: vec![],
        };
        Box::pin(async { Ok(vec![cause]) })
    }
}

#[tokio::test]
async fn a_space_that_ends_while_a_conversation_is_open_hands_on_nothing_and_is_no_news() {
    use crate::clotho::field::Field;
    use canon::{Ending, Event, SpaceEnded};
    use psys_behavior::{
        contacts::{Policy, Room},
        host::Store,
        notices::{News, Notices},
    };
    use psys_world::space::{Upstream as _, board::Reader};
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let seat = Arc::new(crate::seat::open(dir.path().join("seat")).unwrap());
    let home = crate::index::owner();
    let desk = full().spaces.remove(1);
    let stream = owner("desk", &home).unwrap();
    open(seat.as_ref(), &desk, &stream, At(1)).await.unwrap();

    let (store, key) = (
        Store::new(seat.clone()),
        psys_outlets::store::SessionKey {
            owner: home.clone(),
            name: "talk".into(),
        },
    );
    let (host, talk, judges) = (Arc::new(Quiet), Arc::new(Quiet), Arc::new(Quiet));
    let room = Room::new(
        store.clone(),
        host.clone(),
        talk.clone(),
        judges.clone(),
        key.clone(),
        Policy::parse(
            r#"{"cap":20,"window_ms":86400000,"first_gap_ms":1,"quiet":["22:00","08:00"]}"#,
        )
        .unwrap(),
    );
    room.open().await.unwrap();
    let notices = Notices::new(store, host, talk, judges, key, home.clone(), Arc::new(room));
    notices.open().await.unwrap();
    let notices = Arc::new(notices);
    let about = "desk/external/plan";
    let offer = async || {
        let news = News {
            key: format!("{about}/gist/1"),
            about: about.into(),
            version: 1,
            title: "plan".into(),
            text: "The fee went up.".into(),
            address: "notes/plan.md".into(),
            manner: Default::default(),
            reality: canon::Reality::Real,
            sources: vec![],
        };
        notices.offer(&news).await.unwrap()
    };
    let gate = || standing::Gate::new(seat.clone(), stream.clone());
    let field = Field {
        space: "desk".into(),
        board: Reader::new(
            space(&desk, 1).unwrap(),
            stream.clone(),
            seat.clone() as Arc<dyn Commit>,
        ),
        gate: gate(),
        reality: canon::Reality::Real,
        seat: seat.clone(),
        memory: None,
        notices: Some(notices.clone()),
        manner: Default::default(),
        back: None,
        seen: Default::default(),
        landed: Default::default(),
        told: Default::default(),
        research: None,
        done: Default::default(),
    };
    let link = standing::Handing {
        upstream: Steady,
        gate: gate(),
    };
    let stands = async || {
        field.pass().await.unwrap();
        let waiting = notices.waiting().await.unwrap().len();
        (waiting, link.causes(At(9)).await.unwrap().len())
    };
    assert!(offer().await);
    assert_eq!(stands().await, (1, 1));

    let event = Event::SpaceEnded(SpaceEnded {
        how: Ending::Stopped,
        matter: None,
    });
    let stopped = |known: &Standing| known.ended.is_some();
    put(seat.as_ref(), &stream, At(2), "ended", &event, stopped)
        .await
        .unwrap();
    assert_eq!(stands().await, (0, 0));

    // It is started again, and what nobody was told is news once more.
    open(seat.as_ref(), &desk, &stream, At(3)).await.unwrap();
    assert!(offer().await);
    assert_eq!(stands().await, (1, 1));
}

#[test]
fn a_life_belongs_only_to_a_story_told_in_turns() {
    let lives = |reality: &str, protocol: &str| {
        let declared = core(
            json!({"engines":{"required":["clotho"]},"spaces":[{"id":"lab",
            "reality":reality,"protocol":protocol,"missed_time":"each"}]}),
        );
        spaces::lives(&space(&declared.spaces[0], 1).unwrap())
    };
    assert!(lives("fiction", "turns"));
    assert!(!lives("fiction", "blind_round"));
    assert!(!lives("real", "turns") && !lives("hypothetical", "turns"));
}

#[tokio::test]
async fn a_picture_that_is_missing_holds_back_only_its_own_question() {
    use psys_world::space::Agenda as _;
    let dir = tempfile::tempdir().unwrap();
    let asks = |id: &str, files: &[&str]| {
        json!({"id":id,"question":"Do we move?","evidence":[
            {"id":"plan","text":"The plan.","files":files},{"id":"fee","text":"The fee."}]})
    };
    std::fs::create_dir(dir.path().join("spaces")).unwrap();
    let file = json!([asks("drawn", &["plan.png"]), asks("plain", &[])]);
    std::fs::write(dir.path().join("spaces/desk.json"), file.to_string()).unwrap();
    let questions = question::Questions::new(dir.path(), "desk", crate::index::owner(), pair());
    let asked = async || {
        let matters = questions.matters(At(1)).await.unwrap();
        let ids = matters.iter().map(|one| one.id.split('-').next().unwrap());
        ids.map(str::to_owned).collect::<Vec<_>>()
    };
    assert_eq!(asked().await, ["plain"]);
    std::fs::write(dir.path().join("spaces/plan.png"), b"berth").unwrap();
    assert_eq!(asked().await, ["drawn", "plain"]);
}

#[test]
fn only_the_followed_folder_is_quiet_and_not_a_space_that_is_named_alike() {
    let (here, other) = (Path::new("/work/quay"), Path::new("/work/pier"));
    assert!(follows(&field(here).id, here));
    assert!(!follows(&field(other).id, here));
    assert!(!follows("field-reports", here));
}
