// SPDX-License-Identifier: AGPL-3.0-only
//! What the engines do beside the conversation.
use super::{clotho::World, lachesis::Behavior, memory::Memory, storage::Storage, *};
use crate::{
    clotho::later::Later,
    corpus::{Streams, stream},
    declared::standing::Gate,
    pieria::persona::Behaving,
};
use psys_cognition::mind::external::{
    arrivals::{Arrivals, Shelf},
    documents::Documents,
};
use psys_kit::background::Background;
use psys_outlets::run::Worker;
use psys_types::{Cancel, Owner};
use psys_world::space::Minutes;
use tokio::sync::{Notify, watch};

/// Runs until the background ends, woken with its workers.
fn beside<F: Future<Output = ()> + Send + 'static>(
    ask: Ask,
    background: &mut Background,
    run: impl FnOnce(watch::Receiver<()>, Cancel) -> F,
) {
    let run = run(background.wake.subscribe(), background.cancel.clone());
    background.beside(ask.rt.spawn(run));
}

pub(super) fn start(
    ask: Ask,
    base: &mut Base,
    (world, later): (World, Option<Later>),
    behavior: &mut Behavior,
    memory: &Memory,
    goals: &Arc<crate::goals::Goals>,
    background: &mut Background,
) -> Result<Option<Arc<Behaving>>, Failure> {
    let (key, seat) = (base.storage.key.clone(), base.storage.seat.clone());
    let mind = memory.mind.as_ref().map(|(engine, _)| engine.clone());
    let behaving = behavior.engine.take().map(|engine| {
        Arc::new(Behaving {
            engine,
            mind: mind.clone(),
            talk: behavior.talk.clone(),
            owner: key.owner.clone(),
            postman: behavior.postman.clone(),
        })
    });
    let mut streams = Streams::new();
    for engine in [psys_corpus::seat::MEMORY, psys_corpus::seat::COMPLETION] {
        streams.insert(stream(engine, &key.owner));
    }
    remember(ask, base, memory, background);
    let World {
        village,
        mut kernel,
        attached,
        members,
        pictures,
        ..
    } = world;
    let tiers = &base.models.tiers;
    if let Some((owner, engine)) = village.worker {
        use crate::clotho::{Recollection, space};
        let shift = base.models.shift;
        let memories =
            mind.map(|engine| Arc::new(Recollection::new(engine, key.owner.clone(), shift)));
        let engine = engine
            .with_meetings(tiers.profile(CallKind::WorldMeeting))
            .with_memories(memories)
            .with_profiles(members.of(crate::declared::VILLAGE))
            .map_err(|cause| unset(format!("the space village: {}", cause.0)))?;
        // Its events are fiction, whatever a plan or a resident says.
        let on = base.settings.village_on;
        let stream = owner.clone();
        let mut attached = engine.attach(&mut kernel, space(), on, owner, shift);
        let mut declared = base.settings.spaces.iter();
        if let Some(village) = declared.find(|one| one.id == crate::declared::VILLAGE) {
            let receipts = tiers.receipts.clone();
            attached = attached.and_then(|()| {
                crate::declared::spaces::hold(&mut kernel, village, receipts, stream)
            });
        }
        attached.map_err(|_| Failure::new(Exit::Session, Module::CRADLE.cause()))?;
    }
    let told = Arc::new(Notify::new());
    let attached = (attached, later);
    let rooms = spaces(ask, base, behavior, memory, attached, &told, background);
    if let (Some(notices), Some(own)) = (behavior.news.clone(), &behaving) {
        let desk = crate::pieria::notices::Desk {
            notices,
            engine: own.engine.clone(),
            talk: own.talk.clone(),
            owner: key.owner.clone(),
            person: ask.product.introduction(),
            profile: tiers.profile(CallKind::Reaction),
            host: tiers.beside_steps(&key.owner),
            events: ask.events.clone(),
            told,
        };
        beside(ask, background, |wakes, cancel| desk.run(wakes, cancel));
    }
    for space in kernel.running() {
        let owner = space.owner().clone();
        streams.insert(stream(Worker::name(&space), &owner));
        let of = space.space();
        let host = tiers.space(crate::clotho::rank(of), of.id(), pictures.clone(), &members);
        background.start(ask.rt, host, seat.clone(), owner, space);
    }
    let check_ins = ask.product.check_ins();
    if let Some(own) = &behaving
        && let Some(room) = own.engine.room.clone()
        && !check_ins.is_empty()
        // One command has no screen to say anything on afterwards.
        && !ask.once
    {
        let rhythm = crate::declared::rhythm::Rhythm {
            check_ins,
            engine: own.engine.clone(),
            grounds: crate::declared::grounds::Grounds {
                goals: goals.clone(),
                room: room.clone(),
                notices: behavior.news.clone(),
                rooms,
                reported: Default::default(),
            },
            room,
            talk: own.talk.clone(),
            seat: seat.clone(),
            owner: Owner::new(key.owner.product(), key.owner.person(), "room")
                .expect("fixed agent"),
            agent: ask.product.behaves().agent().into(),
            person: ask.product.introduction(),
            profile: tiers.profile(CallKind::Reaction),
        };
        beside(ask, background, |wakes, cancel| {
            rhythm.run(seat, tiers.memory(), wakes, cancel)
        });
    }
    keep(ask, base, streams, background);
    Ok(behaving)
}

/// The worker of the memory, with everything it reads from outside of the conversations.
fn remember(ask: Ask, base: &Base, memory: &Memory, background: &mut Background) {
    let Base {
        models,
        storage: store,
        talk,
        settings,
        ..
    } = base;
    let (tiers, seat) = (&models.tiers, store.seat.clone());
    let owner = store.key.owner.clone();
    if let Some((engine, models)) = &memory.mind {
        let engine = models.stopping(engine.clone(), background.cancel.clone());
        let shared = || crate::memory::workspace::SHARED.into();
        let extract = || tiers.profile(CallKind::Extract);
        let originals = memory.originals.as_ref();
        let learned = originals.filter(|_| memory.learning).map(|originals| {
            let library =
                crate::git::learned::Library::new(talk.exclusions.clone(), ask.product.members());
            let cancel = background.cancel.clone();
            let hearing = library.clone().hear(&background.wake, cancel);
            background.beside(ask.rt.spawn(hearing));
            Documents::new(originals.clone(), library, shared(), extract())
        });
        let arrivals = originals.iter().flat_map(|originals| {
            let from = |shelf: &Arc<dyn Shelf>| {
                Arrivals::new((*originals).clone(), shelf.clone(), shared(), extract())
            };
            memory.shelves.iter().map(from)
        });
        let engine =
            crate::hygiene::Tended::new(engine, memory.past.clone(), memory.hygiene.clone())
                .with_talks(memory.talks.clone())
                .with_documents(learned)
                .with_arrivals(arrivals.collect());
        background.start(ask.rt, tiers.memory(), seat, owner, engine);
    } else if settings.moirai {
        let engine =
            psys_cognition::moirai::Moirai::new(seat.clone(), String::new(), String::new())
                .with_profile(tiers.drawing())
                .with_past(Arc::new(store.db.clone()));
        background.start(ask.rt, tiers.memory(), seat, owner, engine);
    }
}

/// Who takes the longer questions of the spaces that watch real work.
///
/// # Errors
/// Names a setting for them that cannot work.
pub(super) fn later(base: &Base, world: &World) -> Result<Option<Later>, Failure> {
    if world.attached.watching.is_empty() {
        return Ok(None);
    }
    let tiers = &base.models.tiers;
    let owner = base.storage.key.owner.clone();
    let books = (tiers.meter.clone(), tiers.receipts.clone(), owner);
    crate::clotho::later::plan(crate::cloud::services(), books, tiers.line.clone())
}

/// The spaces that watch real work and the rooms on it. Returns the minutes of the rooms.
fn spaces(
    ask: Ask,
    base: &Base,
    behavior: &Behavior,
    memory: &Memory,
    (attached, later): (crate::declared::spaces::Attached, Option<Later>),
    told: &Arc<Notify>,
    background: &mut Background,
) -> Vec<(String, Gate, Arc<Minutes>)> {
    let Storage { key, seat, .. } = &base.storage;
    let news = &behavior.news;
    for (space, owner, landed) in attached.watching {
        use psys_world::space::{board::Reader, research::Research};
        let research = later.clone().map(|(provider, plan)| {
            let gate = Arc::new(Gate::new(seat.clone(), owner.clone()));
            let stands = move || -> psys_outlets::BoxFuture<'static, _> {
                let gate = gate.clone();
                Box::pin(async move { Ok(gate.now().await?.ended.is_none()) })
            };
            Research::new(space.clone(), owner.clone(), seat.clone(), provider, plan)
                .with_standing(Arc::new(stands))
        });
        let field = crate::clotho::field::Field {
            space: space.id().into(),
            reality: space.reality(),
            gate: Gate::new(seat.clone(), owner.clone()),
            board: Reader::new(space, owner, seat.clone()),
            seat: seat.clone(),
            memory: (memory.originals.clone().filter(|_| memory.mind.is_some()))
                .map(|originals| (originals, key.owner.clone())),
            notices: news.clone(),
            landed,
            told: told.clone(),
            research,
            done: Default::default(),
        };
        beside(ask, background, |wakes, cancel| field.run(wakes, cancel));
    }
    let mut rooms = vec![];
    if let Some(notices) = news.clone().filter(|_| !attached.ended.is_empty()) {
        let taken_back = crate::clotho::minutes::retract(notices, attached.ended);
        background.beside(ask.rt.spawn(taken_back));
    }
    for (space, owner, minutes, ended) in attached.meeting {
        let id = space.id().to_owned();
        let gate = || Gate::new(seat.clone(), owner.clone());
        rooms.push((id.clone(), gate(), minutes.clone()));
        let Some(notices) = news.clone() else {
            continue;
        };
        let rounds = crate::clotho::minutes::Rounds {
            space: id,
            minutes,
            gate: gate(),
            notices,
            ended,
            told: told.clone(),
        };
        beside(ask, background, |wakes, cancel| rounds.run(wakes, cancel));
    }
    rooms
}

/// Keeps the projections current and what teaches models later.
fn keep(ask: Ask, base: &mut Base, mut streams: Streams, background: &mut Background) {
    let collection = base.storage.collection.take();
    let (Ask { product, .. }, Storage { key, seat, .. }) = (ask, &base.storage);
    let project = psys_kit::project::id(&base.talk.start.opening.grant.folder);
    let agent = product.behaves();
    let owners = |watched: &[String]| {
        crate::views::owners(&key.owner, agent.agent(), Some(&project), watched)
    };
    if base.storage.views.durable {
        let (views, owners) = (base.storage.views.clone(), owners(&base.settings.watched));
        beside(ask, background, |wakes, cancel| {
            views.keep(seat.clone(), owners, wakes, cancel)
        });
    }
    if let Some(collection) = collection {
        let room = Owner::new(key.owner.product(), key.owner.person(), "room");
        let owners = owners(&[]);
        let owners = owners.iter().chain(&room).chain([&key.owner]);
        let engine = psys_outlets::stream::LACHESIS;
        streams.extend(owners.map(|owner| stream(engine, owner)));
        let source = crate::corpus::Source {
            sessions: base.storage.db.clone(),
            current: key.clone(),
            ledger: seat.clone(),
            receipts: Arc::new(psys_runtime::drive::receipts::FileReceipts::at(ask.dir)),
            dir: ask.dir.into(),
            streams,
            signals: product.feedback().signals,
        };
        beside(ask, background, |wakes, cancel| {
            collection.keep(source, wakes, cancel)
        });
    }
}
