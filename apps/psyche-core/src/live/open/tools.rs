// SPDX-License-Identifier: AGPL-3.0-only
//! The parts of the runtime: the writer of each journal, the hands and the goals.
use super::{conversation::Held, storage::Storage, *};

pub(super) struct Tools {
    pub noted: Arc<noted::Noted>,
    pub advisor: Arc<psys_kit::advisor::Advisor>,
    pub placer: Option<Arc<placing::Placer>>,
    /// The rules of the person. Empty until Lachesis opens.
    pub rules: Arc<OnceLock<Arc<psys_behavior::habits::Habits>>>,
    /// The engines start later. The tool finds them once they have.
    pub status: Arc<crate::status::Status>,
    pub tidying: Arc<crate::pieria::persona::Tidying>,
    pub screens: crate::screens::Screens,
    pub scenarios: Arc<crate::scenarios::Scenarios>,
    pub goals: Arc<crate::goals::Goals>,
    pub goal_note: Option<String>,
    /// The spaces are attached later. The tool finds them once they are.
    pub spaces: crate::clotho::spaces::Spaces,
}

pub(super) fn bind(ask: Ask, base: &Base, held: Held) -> Result<(Tools, Assembly), Failure> {
    let Base {
        settings,
        storage: store,
        access,
        talk,
        models,
    } = base;

    let Storage {
        db,
        key,
        seat,
        stores,
        ..
    } = store;
    let switch = &models.switch;
    let mut parts = runtime(ask, base, held);
    let (dir, grant) = (ask.dir, &talk.start.opening.grant);
    let hands = hands::hands(key.clone(), &grant.folder, dir, access.reach)?;
    parts.child_hands = Some(hands::children(grant, dir, access.reach)?);
    parts.child_tools = psys_kit::hands::child_tool;
    if psys_kit::code_mode::offered(&talk.start.opening) {
        hands::code_mode(&mut parts)?;
    }
    parts.classify = hands::classify;
    let read_only = access.external.read_only();
    parts.classify_call = Some(Arc::new(move |tool, args| read_only.kind(tool, args)));
    parts.child_model = Some(access.contexts.efforts(switch.worker_model()));
    parts.child_connection = Some(switch.child_connection());
    if !ask.bridged {
        parts.guards = Some(psys_runtime::WorkGuards {
            edits: |tool| matches!(tool, "write" | "edit"),
            runs: |tool| tool == "shell",
            verify: talk.unattended_shell,
        });
    }
    parts.seat = Some(seat.clone());
    let list = psys_kit::work_list::WorkList::new(db.clone(), key.clone(), &talk.items);
    let noted = Arc::new(noted::Noted::new(ask.events.clone()));
    let advisor = psys_kit::advisor::Advisor::new(db.clone(), key.clone(), {
        let noted = noted.clone();
        move |run, about, text| noted.tell(run, about, text)
    });
    let advisor = Arc::new(advisor.reviewed(models.adviser.clone()));
    parts.advisor = Some(advisor.clone());
    parts.unfinished = Some({
        let (list, planning) = (list.clone(), talk.planning.clone());
        Arc::new(move |cx| {
            let (room, mut work) = list.outstanding(cx);
            // Planning cannot do the work, so its answer stands.
            if planning.on() {
                work.iter_mut().for_each(|item| item.hold = false);
            }
            (room, work)
        })
    });
    let rules = Arc::new(OnceLock::new());
    let hands = psys_kit::actions::wrap(
        hands,
        db.clone(),
        key.clone(),
        Arc::new(crate::memory::Memory {
            seat: seat.clone(),
            enabled: settings.moirai,
            rules: rules.clone(),
        }),
    );
    let hands =
        psys_kit::look_back::counted(hands, db.clone(), key.clone(), Some(models.savings.clone()));
    // Memory and its recall index follow a deletion at once.
    let refresh: delete::Refresh = {
        let (owner, index) = (key.owner.clone(), store.durable.clone());
        let (seat, past) = (seat.clone(), db.clone());
        Arc::new(move |lines| {
            let (owner, index) = (owner.clone(), index.clone());
            let (seat, past) = (seat.clone(), past.clone());
            Box::pin(async move {
                crate::memory::deleted(seat, past, &owner, &lines, index.as_deref())
                    .await
                    .is_ok()
            })
        })
    };
    let hands = delete::wrap(hands, db.clone(), key.clone(), Some(refresh));
    let hands = crate::directory::wrap(hands, seat.clone(), key.owner.clone());
    let hands = psys_kit::guide::wrap(hands, crate::guide::manual());
    let hands = psys_kit::tool_help::wrap(hands, hands::rare());
    let hands = list.wrap(hands);
    let status = Arc::new(crate::status::Status::default());
    let hands = access
        .contexts
        .wrap(crate::status::wrap(hands, status.clone()));
    let tidying = Arc::new(crate::pieria::persona::Tidying::default());
    let hands = crate::pieria::persona::wrap(hands, tidying.clone());
    let hands = psys_kit::provider_auth::wrap(
        hands,
        db.clone(),
        key.clone(),
        Arc::new(crate::provider_auth::Accounts::new({
            let switch = switch.clone();
            Arc::new(move || switch.now().provider())
        })),
    );
    let hands = psys_kit::forge::wrap(
        hands,
        db.clone(),
        key.clone(),
        Arc::new(crate::git::agent::Desk::new(
            format!("{}/{}", ask.product.agent.id, key.name),
            grant.folder.clone().into(),
            access.reach == Reach::Full,
        )),
    );
    let hands =
        crate::originals::agent::wrap(hands, stores.clone(), seat.clone(), key.owner.clone());
    let seen = stores.as_ref().and_then(|stores| stores.capture.clone());
    let seen = seen.zip(store.collected.as_ref()).map(|(store, place)| {
        Arc::new(crate::screens::Seen {
            store,
            db: db.clone(),
            key: key.clone(),
            journal: place.seat.clone(),
        })
    });
    let screens = crate::screens::Screens::new(
        &store.connected,
        seen,
        &ask.product.agent.id,
        models.adviser.clone(),
    );
    let hands = screens.wrap(hands, db, key);
    let scenarios = crate::scenarios::Scenarios::open(&crate::scenarios::Here {
        product: ask.product,
        connected: &store.connected,
        approvals: ask.product.approvals,
        sessions: dir,
        folder: grant.folder.clone().into(),
        model: (
            talk.start.opening.model.clone(),
            talk.start.opening.effort.clone(),
        ),
    })?;
    let scenarios = Arc::new(scenarios);
    let hands = psys_kit::scenario::wrap(
        hands,
        db.clone(),
        key.clone(),
        Arc::new(crate::scenarios::Desk(scenarios.clone())),
    );
    let spaces = crate::clotho::spaces::Spaces::default();
    let hands = psys_kit::space::wrap(hands, db.clone(), key.clone(), Arc::new(spaces.clone()));
    let external = access.servers_in(&grant.folder)?;
    if !ask.bridged {
        external.serve_programs(&mut parts);
        // Only a child that the model delegates to gets a copy, never a program.
        let plain = parts.child_hands.clone().expect("bound above");
        let copies = psys_kit::copies::Copies::new(
            // Nothing is made before a child needs one, so no folder of
            // Psyche's own is needed to open a session.
            config::home()
                .unwrap_or_else(|_| dir.to_path_buf())
                .join("copies"),
            &models.affinity,
            talk.planning.clone(),
        );
        parts.child_hands = Some(hands::copying(plain, dir, access.reach, copies)?);
    }
    // Programs were bound above, and they hold their results whole.
    parts.child_hands = (parts.child_hands.take())
        .map(|bind| psys_kit::look_back::children(bind, db.clone(), Some(models.savings.clone())));
    parts.hands = Some(external.wrap(hands, key.clone()));
    let placer = models.adviser.clone().map(|judge| {
        Arc::new(placing::Placer {
            judge,
            choose: switch.worker_model(),
            opening: talk.start.opening.clone(),
            told: Default::default(),
        })
    });
    // One command has no next answer that another effort could serve.
    if let Some(judge) = models.adviser.clone().filter(|_| !ask.once) {
        let (db, key, noted) = (db.clone(), key.clone(), noted.clone());
        parts.turn_observer = Some(Arc::new(depth::Depth(Arc::new(depth::Asks {
            judge,
            opening: talk.start.opening.clone(),
            journal: Box::new(move || Some(db.entries(&key).ok()?.items)),
            tell: Box::new(move |run, text, effort| {
                let about = psys_kit::advisor::About::Turn;
                noted.suggest(run, about, text, Some(effort));
            }),
            told: Default::default(),
        }))));
    }
    let goals = Arc::new(match ask.bridged {
        true => crate::goals::Goals::default(),
        false => goals(ask, base, placer.clone()),
    });
    // A goal that cannot be read must not keep the conversation closed.
    let goal_note = ask.rt.block_on(goals.load()).unwrap_or_else(|cause| {
        eprintln!("psyche: The open goals cannot be read. {cause}");
        None
    });
    let goal_note = goal_note.filter(|text| {
        let last = talk.told(|name| name == crate::goals::NOTE);
        crate::goals::news(last, text)
    });
    let tools = Tools {
        noted,
        advisor,
        placer,
        rules,
        status,
        tidying,
        screens,
        scenarios,
        goals,
        goal_note,
        spaces,
    };
    Ok((
        tools,
        Assembly {
            parts,
            plugs: Plugs::default(),
        },
    ))
}

/// The runtime with its models and the journals of the conversation and its children.
fn runtime(ask: Ask, base: &Base, Held { writer, gate }: Held) -> Parts {
    let Base {
        settings,
        storage,
        models,
        ..
    } = base;
    let Storage { db, key, .. } = storage;
    let switch = &models.switch;
    let lanes = models.lanes.clone();
    let parent = key.clone();
    let sessions = db.clone();
    let routes = switch.clone();
    let model = psys_runtime::Routes::model(switch.as_ref(), key);
    let mut parts = Parts::new(model, gate, move |requested| {
        if requested == &parent {
            return Ok(writer.clone());
        }
        if requested.owner != parent.owner {
            return Err(StoreError::Unsure("child owner differs from parent".into()));
        }
        // The runtime supplies the recorded child key again on recovery.
        // Only a missing file permits creation. Never replace a busy journal.
        let child = match sessions.resume(requested) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => sessions.create(requested),
            other => other,
        };
        child
            .map(|file| Locked {
                child: Some(routes.clone()),
                ..Locked::new(file, Default::default())
            })
            .map_err(|e| StoreError::Unsure(e.to_string()))
    });
    parts.routes = Some(switch.clone());
    parts.outlive_outage = !ask.once;
    parts.interactive_preview = ask.interactive();
    // One command has no later request that a prepared summary could serve.
    parts.early_summary = !ask.once;
    if let Some(pass) = crate::stencil::pass() {
        parts.relevance = pass.relevance(lanes.clone(), models.refusals.clone());
        psys_kit::hands::use_web(pass.web(lanes, models.refusals.clone()));
    } else {
        psys_kit::hands::use_web(psys_kit::hands::WebAccess {
            receipts: Some(lanes),
            ..Default::default()
        });
    }
    let folded =
        psys_kit::outline::Folded::new(parts.relevance.clone()).judged(models.adviser.clone());
    parts.outline = Some(Arc::new(
        folded
            .reporting(models.savings.clone())
            .control(crate::stencil::control()),
    ));
    parts.private_model = Some(models.tiers.periodic());
    parts.line = models.tiers.line.clone();
    if settings.pieria {
        parts.selector = Some(Arc::new(crate::pieria::evidence::Selection {
            key: key.clone(),
            windows: models.windows.clone(),
        }));
    }
    parts.context_window = models.windows.setting;
    parts
}

fn goals(
    ask: Ask,
    Base {
        storage: store,
        talk,
        ..
    }: &Base,
    placer: Option<Arc<placing::Placer>>,
) -> crate::goals::Goals {
    let (db, children, key) = (store.db.clone(), store.db.clone(), store.key.clone());
    let folder = std::path::PathBuf::from(&talk.start.opening.grant.folder);
    // Every conversation of the project reads the same pages.
    let project = psys_kit::project::top(&folder);
    let methods = ask.product.methods();
    crate::goals::Goals::new(crate::goals::Desk {
        seat: store.seat.clone(),
        owner: key.owner.clone(),
        folder,
        pages: {
            let (methods, project) = (methods.clone(), project.clone());
            Box::new(move |name| crate::workflow::page(&methods, &project, name))
        },
        methods: Box::new(move |name| crate::workflow::steps(&methods, &project, name)),
        journal: Box::new(move || {
            let entries = db
                .entries(&key)
                .map_err(|e| format!("The journal cannot be read: {e:?}"))?;
            Ok(entries.items)
        }),
        placer,
        worker: {
            let dir = ask.dir.to_path_buf();
            Box::new(move |child| {
                let unread = |e: &dyn std::fmt::Debug| {
                    format!("The journal of a child cannot be read: {e:?}")
                };
                if psys_kit::children::in_copy(&dir, child).map_err(|e| unread(&e))? {
                    return Ok(None);
                }
                let entries = children.entries(child).map_err(|e| unread(&e))?;
                Ok(Some(entries.items))
            })
        },
        now: || Wall.now(),
    })
}
