// SPDX-License-Identifier: AGPL-3.0-only
//! What the engines do beside the conversation.
use super::{clotho::World, lachesis::Behavior, memory::Memory, storage::Storage, tools::Tools, *};
use crate::{
    clotho::{
        issues::Door,
        later::Later,
        opened::{Catalog, Everything},
        spaces::Desk,
        studio::{self, Studio},
        tending::{Back, How, Rooms, Tending},
    },
    corpus::{Streams, stream},
    declared::spaces::Attached,
    pieria::{people::Cast, persona::Behaving},
};
use psys_behavior::notices::Manner;
use psys_cognition::mind::external::{
    arrivals::{Arrivals, Shelf},
    documents::Documents,
};
use psys_kit::background::Background;
use psys_outlets::run::Worker;
use psys_types::{Cancel, Owner};
use tokio::sync::{Notify, watch};

/// Runs until the background ends, woken with its workers.
fn beside<F: Future<Output = ()> + Send + 'static>(
    ask: Ask,
    background: &mut Background,
    run: impl FnOnce(watch::Receiver<()>, Cancel) -> F,
) {
    crate::clotho::tending::beside(ask.rt.handle(), background, run);
}

pub(super) fn start(
    ask: Ask,
    base: &mut Base,
    (world, later): (World, Option<Later>),
    behavior: &mut Behavior,
    memory: &Memory,
    tools: &Tools,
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
        cast,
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
    let rooms = spaces(
        (ask, base, tools),
        (behavior, memory),
        (attached, cast, later),
        &told,
        background,
    )?;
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
                goals: tools.goals.clone(),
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
pub(super) fn later(ask: Ask, base: &Base, world: &World) -> Result<Option<Later>, Failure> {
    // A watch can also be opened by talking.
    let opens = base.settings.opens_spaces && !ask.bridged;
    if world.attached.watching.is_empty() && !opens {
        return Ok(None);
    }
    let tiers = &base.models.tiers;
    let owner = base.storage.key.owner.clone();
    let books = (tiers.meter.clone(), tiers.receipts.clone(), owner);
    crate::clotho::later::plan(crate::cloud::services(), books, tiers.line.clone())
}

/// The spaces that watch real work, the rooms on it and whatever is opened by talking. Returns
/// the minutes of the rooms that were there from the start.
fn spaces(
    (ask, base, tools): (Ask, &Base, &Tools),
    (behavior, memory): (&Behavior, &Memory),
    (attached, cast, later): (Attached, Option<Cast>, Option<Later>),
    told: &Arc<Notify>,
    background: &mut Background,
) -> Result<Rooms, Failure> {
    let Base {
        settings,
        models,
        talk,
        storage: Storage { db, key, seat, .. },
        ..
    } = base;
    let (tiers, news) = (&models.tiers, &behavior.news);
    let opens = settings.opens_spaces && !ask.bridged;
    let seen = Arc::new(Notify::new());
    let tending = || Tending {
        seat: seat.clone(),
        home: key.owner.clone(),
        memory: memory.originals.clone().filter(|_| memory.mind.is_some()),
        news: news.clone(),
        told: told.clone(),
        seen: seen.clone(),
        later: later.clone(),
    };
    let watching = attached.watching.iter();
    let peers: Vec<_> = watching
        .map(|(space, owner, _)| (space.clone(), owner.clone()))
        .collect();
    let back = |id: &str| {
        // One command has no screen to greet anybody on.
        let notices = news.as_ref().filter(|_| !ask.once)?;
        Some(Back {
            events: ask.events.clone(),
            activities: background.activities(),
            engine: format!("{}{id}", psys_outlets::stream::SPACE),
            opened: Wall.now(),
            arrival: notices.arrival().ok()?,
            over: Default::default(),
            rung: Default::default(),
        })
    };
    let follows = |id: &str| settings.field_on && crate::declared::follows(id, talk.folder());
    let greets = peers.iter().find(|(space, _)| follows(space.id()));
    let mut greets = greets.and_then(|(space, _)| back(space.id()));
    let rooms = tending().start(ask.rt.handle(), background, attached, |id| {
        match follows(id) {
            true => How {
                manner: Manner::Quiet,
                back: greets.take(),
                ..How::default()
            },
            false => How::default(),
        }
    });
    let Some(cast) = cast.filter(|_| opens) else {
        return Ok(rooms);
    };
    let home = config::home().map_err(unset)?;
    let folder = talk.may_read().then(|| talk.folder().to_path_buf());
    let mut given = settings.spaces.clone();
    if settings.field_on {
        given.push(crate::declared::field(talk.folder()));
    }
    let catalog = Catalog {
        seat: seat.clone(),
        home: key.owner.clone(),
    };
    let all = Arc::new(Everything {
        catalog: catalog.clone(),
        given,
        folder: talk.folder().to_string_lossy().into_owned(),
    });
    let bell = Arc::new(Notify::new());
    tools.spaces.bind(Desk {
        all: all.clone(),
        bell: bell.clone(),
        db: db.clone(),
        key: key.clone(),
        folder: folder.clone(),
        cast: cast.clone(),
        profile: tiers.profile(CallKind::World),
    });
    // One command ends with its answer. What it opened begins right after it, in a process of
    // its own.
    if ask.once {
        return Ok(rooms);
    }
    if let Some(judge) = models.adviser.clone().filter(|_| settings.finds_issues) {
        let boards = peers.iter().map(|(space, owner)| {
            let id = space.id().to_owned();
            let (space, owner) = (space.clone(), owner.clone());
            (
                id,
                psys_world::space::board::Reader::new(space, owner, seat.clone()),
            )
        });
        let door = Door {
            judge,
            talk: behavior.talk.clone(),
            all,
            boards: boards.collect(),
            seen: seen.clone(),
            bell: bell.clone(),
        };
        beside(ask, background, |wakes, cancel| door.run(wakes, cancel));
    }
    let studio = Studio {
        catalog,
        cast,
        tiers: tiers.clone(),
        members: studio::members(ask.product.members()),
        home,
        folder,
        exclusions: talk.exclusions.clone(),
        sieve: (models.adviser.clone())
            .map(|judge| Arc::new(crate::clotho::sieve::Sifter(judge)) as _),
        files: db.files(&key.owner),
        apart: background.apart(),
        tending: Some(tending()),
        judge: models.adviser.clone(),
        peers,
    };
    beside(ask, background, |wakes, cancel| {
        studio.run(bell, wakes, cancel)
    });
    Ok(rooms)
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
