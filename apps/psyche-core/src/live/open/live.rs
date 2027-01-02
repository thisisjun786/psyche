// SPDX-License-Identifier: AGPL-3.0-only
//! Start the session with everything that the stages opened.
use super::{
    clotho::World, conversation::Conversation, lachesis::Behavior, memory::Memory,
    storage::Storage, tools::Tools, *,
};
use crate::bridge::{Durable, Opened};
use psys_kit::{background::Background, forget::Requested};
use psys_runtime::Live;
use psys_session_journal::Entries;
use psys_types::Cancel;

/// Every stage before the start. The fields drop in this order, the latest stage first.
pub(super) struct Opening {
    pub memory: Memory,
    pub behavior: Behavior,
    pub tools: Tools,
    pub world: World,
    pub later: Option<crate::clotho::later::Later>,
    pub base: Base,
}

/// What the bridge takes over, together with the runtime.
pub(super) struct Ready {
    pub live: Live,
    pub opened: Opened,
    pub requested: Requested,
    pub erase: Option<Durable>,
    pub interrupted: Option<Cancel>,
    pub key: SessionKey,
    pub db: Sessions,
}

/// What an open session still has to record before anyone else speaks to it.
struct Waiting {
    update: Option<String>,
    notes: Vec<(&'static str, String)>,
    words: Option<(String, Delivery)>,
    attachments: Vec<psys_outlets::media::Attachment>,
}

pub(super) fn start(
    ask: Ask,
    all: Opening,
    mut assembly: Assembly,
    (resume, words): (bool, Option<String>),
    folder: &mut Folder,
) -> Result<Ready, Failure> {
    let (rt, product) = (ask.rt, ask.product);
    let Opening {
        mut base,
        mut world,
        later,
        mut tools,
        mut behavior,
        memory,
    } = all;
    register(ask, &mut base, &mut world, &mut assembly.plugs, folder);
    let Assembly { plugs, mut parts } = assembly;
    parts.world = world.village.worker.is_some() || world.attached.running > 0;
    parts.worker = base.talk.start.worker.take();
    parts.kit_workers = std::mem::take(&mut base.talk.start.kits);
    parts.plugs = dispatcher(ask, &base, &memory, plugs, folder)?;
    let Storage { db, key, seat, .. } = &base.storage;
    let (db, key, seat) = (db.clone(), key.clone(), seat.clone());
    let resumed = base.talk.resumed();
    let recorded = match resumed {
        true => Some(db.entries(&key).map_err(storage)?),
        false => None,
    };
    if let Some(entries) = &recorded {
        base.talk.exclusions.recall(entries);
    }
    let (words, notice) = match words {
        Some(text) => {
            let (text, notice) = fit(&base.talk, recorded.as_ref(), text, &folder.files)?;
            (Some((text, Delivery::Immediate)), notice)
        }
        None => (None, None),
    };
    // A request to stop must cancel waiting contacts before anything runs.
    if let (Some(contacts), Some((text, _))) = (&behavior.contacts, &words)
        && rt
            .block_on(contacts.room.heard(text))
            .map_err(|cause| Failure::new(Exit::Session, cause))?
        && contacts.room.policy().check_ins()
    {
        eprintln!("psyche: waiting check-ins are cancelled. Use /contacts open to allow them");
    }
    let interrupted = match ask.app.signals {
        true => Some(crate::signals::listen(rt, ask.events.clone())?),
        false => None,
    };
    if let Some(stop) = &interrupted {
        parts.opening_stop = stop.clone();
    }
    parts.opening_waits = Some(Arc::new(|| eprintln!("{}", crate::seat::WAITING)));
    let app = Icarus::new(parts);
    let mut background = Background::new(
        ask.options.wait_engines,
        crate::seat::engines(),
        crate::report(),
    );
    background.wake = world.wake.clone();
    background.outlive_outage = !ask.once;
    background.model_advice.clone_from(&base.models.advice);
    let watch = Arc::new(crate::debug::Watch {
        activities: background.activities(),
        receipts: psys_runtime::drive::receipts::FileReceipts::at(ask.dir),
        owner: key.owner.clone(),
        models: shown(&base, &world),
        seat: seat.clone(),
        rules: behavior.rules().cloned(),
        contacts: behavior.contacts.clone(),
        turns: Default::default(),
        memory: memory.mind.as_ref().map(|(engine, _)| engine.clone()),
        last: Default::default(),
        spaces: tools.spaces.clone(),
    });
    tools.status.bind(crate::status::Sources {
        watch: watch.clone(),
        db: db.clone(),
        key: key.clone(),
        windows: base.models.windows.clone(),
    });
    let first = words.is_some();
    let talk = &mut base.talk;
    let mut waiting = Waiting {
        notes: notes(ask, talk, base.access.reach, tools.goal_note.take()),
        update: talk.update.take(),
        words: None,
        // The files of this message are refused or saved by the open session.
        attachments: match first {
            true => std::mem::take(&mut folder.attachments),
            false => Vec::new(),
        },
    };
    let mut now = words;
    if !waiting.attachments.is_empty()
        || !talk.active && (waiting.update.is_some() || !waiting.notes.is_empty())
    {
        waiting.words = now.take();
    }
    let how = match resumed || resume {
        true => How::Resume,
        false => How::Create,
    };
    let opening = talk.start.opening.clone();
    let hidden = std::mem::take(&mut base.settings.hidden);
    let live = app.open_with_health(key.clone(), opening, how, now, |health| {
        if let Some(route) = &base.models.judgments {
            route.bind(health);
        }
    });
    let live = rt.block_on(live).map_err(|e| runtime_failure(e, &hidden))?;
    background.live = Some(live.clone());
    let requested = Requested::at(ask.dir, &key);
    let attended = (|| {
        beside(
            ask,
            &base,
            &behavior,
            &tools.screens,
            &tools.scenarios,
            &mut background,
        )?;
        let removal = match resumed {
            true => withdrawn(ask, &base.storage, &requested)?,
            false => None,
        };
        // One notice, since some clients take only one before the first turn.
        let opening = [base.storage.notice.take(), removal];
        let opening = opening.into_iter().flatten().collect::<Vec<_>>().join("\n");
        let standing = Some(opening).filter(|text| !text.is_empty());
        let behavior = &mut behavior;
        let behaving = workers::start(
            ask,
            &mut base,
            (world, later),
            behavior,
            &memory,
            &tools,
            &mut background,
        )?;
        let update = record(ask, &live, base.talk.active, waiting, &hidden)?;
        if let Some(name) = &ask.options.name {
            db.set_title(&key, name)?;
        }
        Ok((standing, behaving, update))
    })();
    let (standing, behaving, pending_folder) = match attended {
        Ok(attended) => attended,
        Err(failure) => {
            // The run may already have words, workers and child processes. Park it as the
            // end of a session does, so that it can go on when it opens again.
            rt.block_on(background.finish(true));
            let _ = rt.block_on(live.close());
            return Err(failure);
        }
    };
    let Base {
        models,
        talk,
        access,
        storage,
        settings,
    } = base;
    let titles = ask.interactive().then(|| {
        let writers = models
            .tiers
            .titles(&key.owner, |model| settings.calls.usual(model));
        let here = (db.clone(), key.clone());
        titles::Titles::new(here, recorded.as_ref(), writers, ask.events.clone())
    });
    let leaving = (settings.opens_spaces && !ask.bridged).then(|| crate::clotho::studio::Leaving {
        catalog: crate::clotho::opened::Catalog {
            seat: seat.clone(),
            home: key.owner.clone(),
        },
        sessions: ask.dir.into(),
        folder: talk.folder().into(),
        model: talk.start.opening.model.clone(),
        engines: settings.engines.join(","),
    });
    let workflow = (!ask.bridged).then(|| crate::workflow::Workflow {
        plan: talk.planning,
        folder: talk.start.opening.grant.folder.into(),
        methods: product.methods(),
        goals: tools.goals,
    });
    let adaptation = behaving.as_ref().and_then(|own| own.engine.habits.clone());
    Ok(Ready {
        live,
        opened: Opened {
            resumed,
            first,
            background,
            advisor: tools.advisor,
            noted: tools.noted,
            pending_folder,
            meter: models.tiers.meter.clone(),
            exclusions: talk.exclusions,
            notice,
            standing,
            adaptation,
            behaving,
            contacts: behavior.contacts,
            questions: behavior.questions,
            off: access.off,
            workflow,
            screens: tools.screens,
            windows: models.windows,
            switch: models.switch,
            via: models.via,
            watch,
            titles,
            leaving,
            spaces: tools.spaces,
        },
        requested,
        erase: storage.durable.map(|index| (index, seat)),
        interrupted,
        key,
        db,
    })
}

/// Everything that adds to a request without an engine of its own.
fn register(
    ask: Ask,
    Base {
        settings,
        storage: store,
        talk,
        ..
    }: &mut Base,
    world: &mut World,
    plugs: &mut Plugs,
    folder: &mut Folder,
) {
    let key = &store.key;
    if let Some(day) = world.village.talk.take() {
        // Neither the day nor news from the village is raised while the
        // person works. A casual message brings what is missing. The plug
        // stays in a run that only works, which still needs its engine.
        plugs.heard.push(Box::new(psys_behavior::space::Offstage {
            plug: assembly::Within {
                key: key.clone(),
                plug: day,
            },
            context: ask.product.context(ask.once),
        }));
        crate::clotho::require(plugs);
    }
    // The check may show no more than the agent could read for itself.
    if settings.checks && !ask.bridged && talk.may_read() {
        use crate::project::{Project, told};
        let last = talk.told(told).map(str::to_owned);
        let project = Project::new(key.clone(), talk.folder(), last);
        plugs.heard.push(Box::new(project.clone()));
        plugs.ended.push(Box::new(project));
    }
    if let Some(behavior) = talk.start.behavior.take() {
        crate::pieria::register(plugs, behavior, &mut folder.instructions);
    } else if talk.start.kit.is_some() && !folder.instructions.fixed.is_empty() {
        folder.instructions.fixed.insert(0, '\n');
    }
    if let Some(kit) = talk.start.kit.take() {
        plugs.instructing.push(Box::new(kit));
    }
    if talk.active
        && ask.once
        && let Some(update) = talk.update.take()
    {
        let pending = std::sync::Mutex::new(Some(update));
        plugs
            .heard
            .push(Box::new(assembly::RecoveredFolder(pending)));
    }
    if talk.active && talk.map_note.is_some() {
        let folder = std::sync::Mutex::new(Some(talk.folder().into()));
        plugs.heard.push(Box::new(crate::map::Recovered(folder)));
    }
}

fn dispatcher(
    ask: Ask,
    base: &Base,
    memory: &Memory,
    plugs: Plugs,
    folder: &mut Folder,
) -> Result<Dispatcher, Failure> {
    let guides = match base.talk.resumed() {
        true => Vec::new(),
        false => input::opening_notes(&folder.guides),
    };
    let instructions = std::mem::take(&mut folder.instructions);
    let plugs = assembly::assemble(plugs, instructions, guides);
    let plugs = ask.app.dispatcher(plugs);
    let plugs = plugs.map_err(|_| unset("invalid plug registration"))?;
    if !base.settings.moirai {
        return Ok(plugs);
    }
    let engine = memory.mind.as_ref().map(|(engine, _)| engine.clone());
    let facts = memory.facts.clone();
    Ok(plugs.with_delivery_restore(move |key, recorded| {
        let notes: Vec<_> = recorded
            .iter()
            // Notes beside a summary have no name. Moirai knows its own.
            .filter(|(name, _)| matches!(name.as_str(), "" | "moirai.opening" | "moirai.heard"))
            .map(|(_, note)| note.clone())
            .collect();
        if let Some(engine) = &engine {
            engine.restore(&key.owner, &key.name, &notes);
        } else if let Some(recall) = &facts {
            recall.restore(&key.owner, &key.name, &notes);
        }
    }))
}

/// The words of one command as they may be recorded, and what the person hears about them.
fn fit(
    talk: &Conversation,
    recorded: Option<&Entries>,
    text: String,
    files: &psys_kit::forget::Files,
) -> Result<(String, Option<String>), Failure> {
    let refused = |cause| Failure::new(Exit::Session, cause);
    // One command cannot ask back. Name the messages instead.
    let late = match recorded {
        Some(entries) if !files.pending() => {
            talk.exclusions.late(&text, entries).map_err(refused)?
        }
        _ => None,
    };
    let late = match late {
        Some(late) => {
            let notice = format!(
                "{} Messages {:?} may hold the detail. Say 'Forget message N' to remove one.",
                late.scope, late.matches
            );
            // Do not start or resume an answer with unguarded history.
            if !late.can_conceal {
                return Err(Failure::new(Exit::NeedsAnswer, notice));
            }
            Some(notice)
        }
        None => None,
    };
    let (text, notice) = talk
        .exclusions
        .input(text, files.attachment_instructions(), talk.active)
        .map_err(refused)?;
    Ok((text, late.or_else(|| notice.map(str::to_owned))))
}

/// The models that `/debug` names.
fn shown(base: &Base, world: &World) -> crate::debug::Models {
    let tiers = &base.models.tiers;
    // The village comes first. Without one it is the space that watches the work.
    let clotho = match (&world.village.worker, world.attached.watching.first()) {
        (Some((owner, _)), _) => Some((crate::debug::WORLD.into(), owner.clone())),
        (None, Some((space, owner, _))) => Some((space.engine(), owner.clone())),
        (None, None) => None,
    };
    let bench = base.models.bench.clone();
    crate::debug::Models {
        moirai: (base.settings.moirai).then(|| tiers.profile(CallKind::Extract).model),
        clotho: clotho.map(|(engine, owner)| crate::debug::Clotho {
            engine,
            owner,
            model: tiers.profile(CallKind::World).model,
        }),
        pieria: base.settings.pieria.then_some(bench),
    }
}

/// What the model hears before the next words.
fn notes(
    ask: Ask,
    talk: &mut Conversation,
    reach: Reach,
    goal: Option<String>,
) -> Vec<(&'static str, String)> {
    let mut notes = Vec::new();
    let mode = ask.options.mode.map(|mode| match mode {
        WorkMode::Plan => crate::protocol::WorkMode::Plan,
        WorkMode::Default => crate::protocol::WorkMode::Default,
    });
    if let Some((name, text)) = mode.map(crate::workflow::mode_note) {
        notes.push((name, text.to_owned()));
    }
    notes.extend(talk.skills.drain(..).map(|skill| ("skill", skill)));
    // An unfinished turn must go first. It goes on with what it knows.
    if talk.active {
        return notes;
    }
    // The recorded tool descriptions stay fixed. Say when this invocation
    // has different access.
    if talk.resumed() && access_changed(&talk.items, reach) {
        let (name, text) = access_note(reach);
        notes.push((name, text.to_owned()));
    }
    notes.extend(talk.map_note.take().map(|text| (crate::map::NOTE, text)));
    notes.extend(goal.map(|text| (crate::goals::NOTE, text)));
    notes
}

/// What runs beside the conversation without an engine.
fn beside(
    ask: Ask,
    base: &Base,
    behavior: &Behavior,
    screens: &crate::screens::Screens,
    scenarios: &Arc<crate::scenarios::Scenarios>,
    background: &mut Background,
) -> Result<(), Failure> {
    let cancel = background.cancel.clone();
    if let Some(ending) = screens.browser.end(&background.wake, cancel.clone()) {
        background.beside(ask.rt.spawn(ending));
    }
    // One question does not wait for a mailbox. A conversation reads along.
    if let Some(stores) = &base.storage.stores
        && !behavior.working
        && let Some(collector) =
            crate::originals::Collector::new(&base.storage.connected, stores, ask.dir)?
    {
        let run = collector.run(&background.wake, cancel.clone());
        background.beside(ask.rt.spawn(run));
    }
    if !ask.bridged && !ask.once {
        let run = scenarios
            .clone()
            .watch(behavior.postman.events.clone(), cancel);
        background.beside(ask.rt.spawn(run));
    }
    Ok(())
}

/// Finish the withdrawals that an earlier process began. Revival has synchronized them
/// with the store by this point.
fn withdrawn(
    ask: Ask,
    Storage {
        db,
        key,
        seat,
        durable,
        ..
    }: &Storage,
    requested: &Requested,
) -> Result<Option<String>, Failure> {
    let entries = db.entries(key).map_err(storage)?;
    let pending = requested.list().is_ok_and(|pending| !pending.is_empty());
    let erased = match durable {
        // The last process may have ended between the seat and the index.
        Some(index) if pending => ask
            .rt
            .block_on(index.erase(&key.owner, seat.clone(), db.clone()))
            .map_err(std::io::Error::other),
        _ => Ok(()),
    };
    let report = erased.and_then(|()| requested.reconcile(key, &entries));
    Ok(report.unwrap_or_else(|_| {
        Some("Cannot read whether earlier removals are complete. Check /history.".into())
    }))
}

/// Record what waited for the open session. Returns the change of the folder that an
/// unfinished run keeps waiting.
fn record(
    ask: Ask,
    live: &Live,
    active: bool,
    mut waiting: Waiting,
    hidden: &[String],
) -> Result<Option<String>, Failure> {
    ask.rt
        .block_on(async {
            // A resumed run can be waiting for a worker to confirm recovery.
            if !active && let Some(note) = waiting.update.take() {
                live.add_note("folder".into(), input::guide_note(note))
                    .await?;
            }
            for (name, text) in waiting.notes {
                let note = Note {
                    text,
                    from: vec![],
                    seen: psys_types::Seen::ModelOnly,
                };
                live.add_note(name.into(), note).await?;
            }
            if let Some((words, delivery)) = waiting.words {
                live.say_with(words, waiting.attachments, delivery, None)
                    .await?;
            }
            Ok(waiting.update)
        })
        .map_err(|e| runtime_failure(e, hidden))
}
