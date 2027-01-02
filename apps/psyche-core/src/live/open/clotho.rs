// SPDX-License-Identifier: AGPL-3.0-only
//! The world of this conversation: its village and the spaces of the product.
use super::{storage::Storage, *};
use crate::{
    declared::{
        pictures::Pictures,
        spaces::{Attached, Ground},
    },
    live::tiers::Members,
};

#[derive(Default)]
pub(super) struct World {
    pub village: Village,
    pub kernel: psys_world::space::Kernel,
    pub attached: Attached,
    /// Wakes every worker beside the conversation, and a space when another hands it something.
    pub wake: Arc<tokio::sync::watch::Sender<()>>,
    pub members: Members,
    pub pictures: Arc<Pictures>,
    /// Who the people of a space are. `None` until the world is open.
    pub cast: Option<crate::pieria::people::Cast>,
}

pub(super) fn open(
    ask: Ask,
    base: &Base,
    writer: std::sync::Weak<SessionStore>,
) -> Result<World, Failure> {
    let Base {
        settings,
        storage: store,
        talk,
        models,
        ..
    } = base;
    let Storage { db, key, seat, .. } = store;
    let mut world = World::default();
    let cast = crate::pieria::people::Cast::new(
        ask.product,
        settings.pieria,
        seat.clone(),
        talk.exclusions.clone(),
        store.views.clone(),
    )?
    .judged_by(Arc::new(models.bench.clone()))
    .advised_by(models.adviser.clone());
    if settings.village_on {
        let talks = JournalTalks {
            db: db.clone(),
            key: key.clone(),
            writer,
        };
        let profile = models.tiers.profile(CallKind::World);
        world.village = load_village(talks, seat.clone(), profile, models.shift, cast.clone())?;
        if settings.declared.is_some() && world.village.worker.is_none() {
            let why = "the declared space village needs its people in cradle.json";
            return Err(unset(why));
        }
    }
    let mut spaces = settings.spaces.clone();
    if settings.field_on {
        spaces.push(crate::declared::field(talk.folder()));
    }
    if !spaces.is_empty() {
        let home = config::home().map_err(unset)?;
        world.pictures = Arc::new(Pictures::new(&home));
        world.members = models.tiers.members(&spaces);
        let declared = settings.declared.as_ref();
        let ground = Ground {
            seat: seat.clone(),
            home: &key.owner,
            members: ask.product.members(),
            cast: &cast,
            profile: models.tiers.profile(CallKind::World),
            models: &world.members,
            meetings: models.tiers.profile(CallKind::WorldMeeting),
            files: home,
            folder: talk.may_read().then(|| talk.folder()),
            exclusions: talk.exclusions.clone(),
            sieve: (models.adviser.clone())
                .map(|judge| Arc::new(crate::clotho::sieve::Sifter(judge)) as _),
            links: declared.map_or(&[], |declared| declared.links()),
            receipts: models.tiers.receipts.clone(),
            wake: Arc::downgrade(&world.wake),
            briefs: &[],
            peers: &[],
        };
        let attaching = ground.attach(&mut world.kernel, &spaces, Wall.now());
        world.attached = ask.rt.block_on(crate::seat::announced(attaching))?;
    }
    world.cast = Some(cast);
    Ok(world)
}
