// SPDX-License-Identifier: AGPL-3.0-only
//! The world of this conversation: its village and the spaces of the product.
use super::{storage::Storage, *};
use crate::declared::spaces::{Attached, Ground};

#[derive(Default)]
pub(super) struct World {
    pub village: Village,
    pub kernel: psys_world::space::Kernel,
    pub attached: Attached,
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
    .judged_by(Arc::new(models.bench.clone()));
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
        let ground = Ground {
            seat: seat.clone(),
            home: &key.owner,
            members: ask.product.members(),
            cast: &cast,
            profile: models.tiers.profile(CallKind::World),
            files: config::home().map_err(unset)?,
            folder: talk.may_read().then(|| talk.folder()),
            exclusions: talk.exclusions.clone(),
            sieve: (models.adviser.clone())
                .map(|judge| Arc::new(crate::clotho::sieve::Sifter(judge)) as _),
        };
        let attaching = ground.attach(&mut world.kernel, &spaces, Wall.now());
        world.attached = ask.rt.block_on(crate::seat::announced(attaching))?;
    }
    Ok(world)
}
