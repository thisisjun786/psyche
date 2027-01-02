// SPDX-License-Identifier: AGPL-3.0-only
//! What the agent remembers, and the recall index behind it.
use super::{lachesis::Behavior, models::Models, storage::Storage, *};
use crate::hygiene::Hygiene;
use psys_cognition::{
    mind::external::{Originals, WithOriginals, arrivals::Shelf},
    moirai::Recall,
};
use psys_outlets::{embed::Embed, past::Past};
use psys_recall_pg::PgView;

pub(super) struct Memory {
    pub mind: Option<(Mind, RecallModels)>,
    pub hygiene: Option<Arc<Hygiene>>,
    /// Recalls the stored facts where the mind is off.
    pub facts: Option<Recall>,
    pub talks: Arc<dyn Past>,
    /// The conversations, and what reached the memory from outside of them.
    pub past: Arc<dyn Past>,
    pub originals: Option<Arc<Originals>>,
    pub shelves: Vec<Arc<dyn Shelf>>,
    /// What the repositories here hold becomes a memory.
    pub learning: bool,
}

pub(super) fn open(
    ask: Ask,
    base: &Base,
    behavior: &Behavior,
    plugs: &mut Plugs,
) -> Result<Memory, Failure> {
    let Base {
        settings,
        storage: store,
        talk,
        models,
        ..
    } = base;
    let (moirai, Storage { db, seat, .. }) = (settings.moirai, store);
    // Only what somebody watches or keeps in Git brings memories from outside of every
    // conversation.
    let learning = moirai && crate::git::in_use();
    let shelves = store.stores.as_ref().filter(|_| moirai);
    let shelves = shelves.map(|stores| stores.shelves(&store.connected, &talk.exclusions));
    let shelves = shelves.unwrap_or_default();
    let watches = |declared: &crate::declared::Declared| declared.watches();
    let outside = learning
        || !shelves.is_empty()
        || settings.field_on
        || settings.declared.as_ref().is_some_and(watches);
    let originals = outside.then(|| {
        let members = ask.product.members();
        let spoken = Arc::new(crate::originals::spoken::Spoken::new(db.clone(), members));
        Arc::new(Originals::new(seat.clone()).with_own_words(spoken))
    });
    let talks: Arc<dyn Past> = Arc::new(db.clone());
    let past = match &originals {
        Some(originals) => Arc::new(WithOriginals {
            talks: talks.clone(),
            originals: originals.clone(),
        }),
        None => talks.clone(),
    };
    let mut all = Memory {
        mind: None,
        hygiene: None,
        facts: None,
        talks,
        past,
        originals,
        shelves,
        learning,
    };
    if !moirai {
        return Ok(all);
    }
    (ask.rt
        .block_on(crate::seat::announced(seat.start("moirai"))))
    .map_err(|_| Failure::new(Exit::Session, Module::Mnemosyne.cause()))?;
    // The folder this session recorded, not the one it is resumed from.
    let folder = &talk.start.opening.grant.folder;
    let workspace = crate::memory::workspace::scope(db, folder, all.originals.clone())
        .ok_or_else(|| Failure::new(Exit::Session, "session has no folder"))?;
    let rules = behavior.rules();
    if switch_or("PSYCHE_MIND", true)? {
        let (recall, kept) = index(ask, store, models)?;
        let view: Arc<dyn View> = match &kept {
            Some(view) => view.clone(),
            None => Arc::new(MemoryView::default()),
        };
        let extract = models.tiers.profile(CallKind::Extract).model;
        let mut engine = memory_engine(seat.clone(), all.past.clone(), view, extract)
            .with_extract_sources(settings.extract_sources)
            .with_workspace(workspace);
        if let Some(name) = &behavior.called {
            engine = engine.with_person_label(store.key.owner.clone(), name.clone());
        }
        if let Some(rules) = rules.cloned() {
            // A rule that the person took back stays out of recall.
            engine = engine.with_withdrawn(move |line| rules.withdrew(line));
        }
        if let Some(chars) = settings.recall_chars {
            engine = engine
                .with_heard_chars(chars)
                .with_recall_limits(chars, Default::default());
        }
        all.hygiene = upkeep(ask, store, all.past.clone())?;
        if let Some(upkeep) = &all.hygiene {
            engine = engine.with_usage(upkeep.clone());
        }
        let engine = filled(ask, store, models, engine, &recall, kept.as_ref())?;
        let talk = current::CurrentTalk {
            engine: engine.clone(),
            db: db.clone(),
            seat: seat.clone(),
        };
        recalls(plugs, rules, &engine, talk);
        plugs.ended.push(Box::new(engine.clone()));
        all.mind = Some((engine, recall));
    } else {
        let mut recall = Recall::new(seat.clone())
            .with_past(Arc::new(db.clone()))
            .with_workspace(workspace);
        if let Some(rules) = rules.cloned() {
            recall = recall.with_withdrawn(move |line| rules.withdrew(line));
        }
        recalls(plugs, rules, &recall, recall.clone());
        all.facts = Some(recall);
    }
    psys_cognition::moirai::require(plugs);
    Ok(all)
}

/// The models that recall here, and the durable index that they share with other sessions.
/// Without PostgreSQL, or if that index is in use otherwise, it lives in this process.
fn index(
    ask: Ask,
    store: &Storage,
    models: &Models,
) -> Result<(RecallModels, Option<Arc<PgView>>), Failure> {
    let (durable, owner) = (store.durable.as_deref(), &store.key.owner);
    let watched = |recall, embed, local| match &models.recalled {
        Some(told) => told.watch(recall, embed, local),
        None => recall,
    };
    let own = |remote: Option<Arc<dyn Embed>>| {
        use crate::{corpus::recall::LOCAL, opengateway::ACCOUNT};
        let embed = if remote.is_some() { ACCOUNT } else { LOCAL };
        // A typed judge takes the place of the local one.
        let local = RecallModels::local(models.judgments.is_none(), remote)?;
        let local = watched(local, Some(embed), Some(LOCAL));
        Ok::<_, Failure>(match crate::stencil::pass().zip(models.pass.clone()) {
            Some((pass, judge)) => pass.rerank(local, judge, models.recalled.clone()),
            None => local,
        })
    };
    let attach = |recall: &RecallModels| Some(ask.rt.block_on(durable?.attach(owner, recall)));
    let (recall, chosen) = match &ask.app.models {
        // The host does not say over which connection they answer.
        Some(recall) => (watched(recall.clone(), None, None), false),
        None => {
            let remote = crate::opengateway::chosen(durable, owner, models.lanes.clone());
            let remote = ask.rt.block_on(remote);
            let chosen = remote.is_some();
            (own(remote)?, chosen)
        }
    };
    let mut kept = attach(&recall);
    if chosen && matches!(kept, Some(Err(crate::recall::IN_USE))) {
        // An open session still uses the local model. Join its index
        // instead of sending every memory for one of our own.
        let local = own(None)?;
        if let Some(Ok(joined)) = attach(&local) {
            kept = Some(Ok(joined));
        }
    }
    Ok(match kept {
        Some(Ok((view, settled))) => (settled, Some(view)),
        Some(Err(cause)) => {
            eprintln!("psyche: {cause}. This session builds its own in memory");
            (recall, None)
        }
        None => (recall, None),
    })
}

/// Store what the last conversation left before anything is archived or this one writes.
fn upkeep(ask: Ask, store: &Storage, past: Arc<dyn Past>) -> Result<Option<Arc<Hygiene>>, Failure> {
    let Some(index) = &store.durable else {
        return Ok(None);
    };
    let (seat, owner) = (store.seat.clone(), store.key.owner.clone());
    let upkeep = Hygiene::new(index.memories(), seat, past, owner);
    (ask.rt
        .block_on(crate::seat::announced(upkeep.open(Wall.now()))))
    .map_err(|cause| {
        let cause = format!(
            "cannot bring the memories up to date ({}). None was lost. Try again",
            cause.0
        );
        Failure(Exit::Session, cause)
    })?;
    Ok(Some(Arc::new(upkeep)))
}

/// Gives the engine its models and everything that is to be found before the first lookup,
/// whose time limit is for finding things.
fn filled(
    ask: Ask,
    store: &Storage,
    models: &Models,
    mut engine: Mind,
    recall: &RecallModels,
    kept: Option<&Arc<PgView>>,
) -> Result<Mind, Failure> {
    let (Ask { rt, options, .. }, Storage { db, key, .. }) = (ask, store);
    // Whoever waits for the engines gets every memory now.
    let (talks, waits) = (db.clone(), !options.wait_engines);
    engine = engine.with_pause(crate::hygiene::PAUSE_MS, move |owner, session| {
        let key = SessionKey {
            owner: owner.clone(),
            name: session.into(),
        };
        waits && talks.held(&key).unwrap_or_default()
    });
    for call in tiers::MEMORY {
        engine = engine.with_profile(call, models.tiers.profile(call));
    }
    if let Some(route) = &models.judgments {
        engine = judgments::attach(route, engine);
    }
    let observed = match std::env::var_os("PSYCHE_PEER_POLICY") {
        Some(raw) => {
            let policy: PeerPolicy = serde_json::from_slice(raw.as_encoded_bytes())
                .map_err(|_| unset("invalid peer observation policy"))?;
            rt.block_on(policy.bind(db, key, store.seat.as_ref()))?
        }
        None => Dreamer::every(key.owner.clone()),
    };
    engine = engine.with_dreamer(observed);
    let cancel = psys_types::Cancel::default();
    // Build the index, or add what a durable one lacks. The first lookup reports a
    // journal this step could not read.
    let _ = rt.block_on(async {
        match store.durable.as_ref().zip(kept) {
            Some((index, view)) => index.follow(&engine, db, &key.owner, view).await,
            None => engine.follow(&key.owner, &cancel).await.map(|_| ()),
        }
    });
    // Words are searchable now. Add vectors within a time limit.
    engine = recall.attach(engine);
    if recall.embed.is_some() || recall.shadow.is_some() {
        let limit = match options.wait_engines {
            true => std::time::Duration::MAX,
            false => VECTORS_WITHIN,
        };
        let done = rt.block_on(async {
            tokio::time::timeout(limit, engine.follow(&key.owner, &cancel)).await
        });
        if done.is_err() {
            eprintln!(
                "psyche: still indexing older memories by meaning. They can be found by words"
            );
        }
    }
    Ok(engine)
}
