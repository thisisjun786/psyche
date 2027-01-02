// SPDX-License-Identifier: AGPL-3.0-only
//! What a product's `core` declaration turns into here: which engines run, which parts of
//! behavior are on, how often the agent may look in on the person and which spaces open. The
//! person's own switches win over the declaration, and a declared engine that is missing stops
//! the start.
use crate::{cli::Exit, program::Failure};
use psys_contract::core::{
    CLOTHO, CheckIn, CoreDeclaration, LACHESIS, Link, MissedTime, Protocol as Way, Reality,
    Running, Space,
};
use psys_kit::{
    core::{Assembled, Switches},
    engines::{Engine, Engines},
};
use psys_outlets::{
    Owner, canon,
    commit::{Claimed, Commit, Committed, Step, StepKey, Unsure},
    projection,
    stream::{EngineId, Scope},
};
use psys_runtime::Module;
use psys_types::At;
use psys_world::space::{self, Missed, Protocol};
use sha2::{Digest, Sha256};
use standing::Standing;
use std::{collections::BTreeMap, env, path::Path};

pub(crate) mod documents;
pub(crate) mod folder;
pub(crate) mod grounds;
pub(crate) mod limits;
pub(crate) mod pictures;
pub(crate) mod question;
pub(crate) mod rhythm;
pub(crate) mod spaces;
pub(crate) mod standing;

/// The village has a worker of its own. Its days come from `cradle.json`.
pub(crate) const VILLAGE: &str = projection::VILLAGE;
/// A space that skips what it missed still takes what is no later than this.
const LATE_MS: u64 = 60 * 60 * 1000;

fn config(message: impl std::fmt::Display) -> Failure {
    Failure::new(Exit::Config, message.to_string())
}

/// The engines of this binary under their public names, and the names they run by.
const BUNDLED: [(&str, &str); 3] = [
    ("atropos", "moirai"),
    (LACHESIS, "pieria"),
    (CLOTHO, "clotho"),
];

fn module(name: &str) -> Module {
    match name {
        "atropos" => Module::MOIRAI,
        CLOTHO => Module::CRADLE,
        _ => Module::Icarus,
    }
}

/// `PSYCHE_SPACES=harbor=off,attic=on`, the person's choice for single spaces.
fn switches(text: Option<&str>) -> Result<Switches, Failure> {
    let pairs = text.into_iter().flat_map(|text| text.split(','));
    let pairs = pairs.map(str::trim).filter(|pair| !pair.is_empty());
    pairs
        .map(|pair| match pair.split_once('=') {
            Some((id, "on")) => Ok((id.to_owned(), true)),
            Some((id, "off")) => Ok((id.to_owned(), false)),
            _ => Err(config("PSYCHE_SPACES must be like harbor=off,attic=on")),
        })
        .collect()
}

/// A declaration with the person's choices. It is not settled until the ledger was asked what
/// each space was before.
#[derive(Clone)]
pub(crate) struct Declared {
    core: CoreDeclaration,
    attached: Engines,
    switches: Switches,
}

impl Declared {
    /// `chosen` are the engines that the person named, if they did. `world` is off once they
    /// switched the world off.
    pub fn new(
        core: &CoreDeclaration,
        chosen: Option<&[String]>,
        world: bool,
    ) -> Result<Self, Failure> {
        let named = env::var_os("PSYCHE_SPACES");
        let named = named.as_deref().map(|text| text.to_str());
        if named == Some(None) {
            return Err(config("PSYCHE_SPACES must be UTF-8"));
        }
        Self::with(core, chosen, world, switches(named.flatten())?)
    }

    fn with(
        core: &CoreDeclaration,
        chosen: Option<&[String]>,
        world: bool,
        mut switches: Switches,
    ) -> Result<Self, Failure> {
        if !world {
            let fiction = core.spaces.iter().filter(|s| s.reality == Reality::Fiction);
            switches.extend(fiction.map(|space| (space.id.clone(), false)));
        }
        let attached = BUNDLED
            .into_iter()
            .filter(|(_, runs)| chosen.is_none_or(|chosen| chosen.iter().any(|name| name == runs)));
        let attached = attached.map(|(name, _)| Engine {
            name,
            module: module(name),
            kinds: &[],
        });
        let this = Self {
            core: core.clone(),
            attached: Engines::new(attached.collect()).map_err(config)?,
            switches,
        };
        this.settle(&BTreeMap::new())?;
        Ok(this)
    }

    /// Whether a space watches real work, also one that is off now. What it found before is in
    /// the memory.
    pub fn watches(&self) -> bool {
        watches(&self.core)
    }

    /// The spaces that are on, each after those that hand something to it.
    pub fn spaces(&self) -> Result<Vec<psys_contract::core::Space>, Failure> {
        let core = self.settle(&BTreeMap::new())?;
        let order = self.core.linked_order().unwrap_or_default();
        let place = |space: &Space| order.iter().position(|id| *id == space.id);
        let mut spaces: Vec<_> = core.open_spaces().cloned().collect();
        spaces.sort_by_key(place);
        Ok(spaces)
    }

    /// What the spaces hand to each other. One that is off hands on nothing.
    pub fn links(&self) -> &[Link] {
        &self.core.links
    }

    /// Refuses a space that the ledger knows with the other reality.
    pub fn settle(&self, known: &BTreeMap<String, canon::Reality>) -> Result<Assembled, Failure> {
        Assembled::new(&self.core, &self.attached, &self.switches, known).map_err(config)
    }

    /// The engines to run, by the names they run under.
    pub fn engines(&self) -> Result<Vec<String>, Failure> {
        let core = self.settle(&BTreeMap::new())?;
        let needed: Vec<_> = core.needed().collect();
        let runs = ["pieria", "moirai", "clotho"].into_iter().filter(|runs| {
            let public = BUNDLED.iter().find(|(_, own)| own == runs);
            public.is_some_and(|(name, _)| needed.contains(name))
        });
        Ok(runs.map(String::from).collect())
    }

    /// What the ledger says each declared space is.
    pub async fn known(
        &self,
        seat: &dyn Commit,
        store: &dyn projection::ProjectionStore,
        home: &Owner,
    ) -> Result<BTreeMap<String, canon::Reality>, Failure> {
        let failed = |_| Failure::new(Exit::Session, "cannot read what the spaces are");
        let mut known = BTreeMap::new();
        for space in &self.core.spaces {
            let owner = owner(&space.id, home)?;
            projection::sync(seat, store, &owner)
                .await
                .map_err(failed)?;
            if let Some(row) = projection::space(store, &owner).await.map_err(failed)? {
                known.insert(space.id.clone(), row.reality);
            }
        }
        Ok(known)
    }
}

/// The switch of the field in `PSYCHE_SPACES`.
const FIELD: &str = "field";

/// The switch in `PSYCHE_SPACES` of the rooms that the judge opens by itself.
const ROOMS: &str = "rooms";

/// Whether the person left the field of the coding agent on.
pub(crate) fn field_wanted() -> Result<bool, Failure> {
    wanted(FIELD)
}

/// Whether rooms may open for an issue that nobody asked about.
pub(crate) fn rooms_wanted() -> Result<bool, Failure> {
    wanted(ROOMS)
}

fn wanted(name: &str) -> Result<bool, Failure> {
    let named = env::var_os("PSYCHE_SPACES");
    let named = named.as_deref().map(|text| text.to_str());
    if named == Some(None) {
        return Err(config("PSYCHE_SPACES must be UTF-8"));
    }
    Ok(switches(named.flatten())?.get(name) != Some(&false))
}

/// The space in which the coding agent follows the documents of its folder. Each folder has
/// one of its own, so that two conversations at work in different places never take the files
/// of the other for a change.
pub(crate) fn field(folder: &Path) -> Space {
    let folder = Sha256::digest(folder.as_os_str().as_encoded_bytes());
    let folder = base16ct::lower::encode_string(&folder);
    Space {
        id: format!("{FIELD}-{}", &folder[..12]),
        reality: Reality::Real,
        protocol: Way::Observe,
        on: true,
        withdrawal: None,
        missed_time: MissedTime::Once,
        run: None,
        limit: None,
        models: BTreeMap::new(),
    }
}

/// Whether this is the space of this followed folder. A product may name its own ones alike.
pub(crate) fn follows(id: &str, folder: &Path) -> bool {
    id == field(folder).id
}

/// The stream of one space.
pub(crate) fn owner(id: &str, home: &Owner) -> Result<Owner, Failure> {
    let owner = Scope::Space { space: id }.owner(home.product(), home.person());
    owner.ok_or_else(|| config(format!("invalid space ID {id:?}")))
}

/// A declared space as Clotho runs it. A dialogue takes `turns` lines at most.
pub(crate) fn space(
    declared: &psys_contract::core::Space,
    turns: u32,
) -> Result<space::Space, Failure> {
    use psys_contract::core::Withdrawal;
    let reality = match declared.reality {
        Reality::Real => space::Reality::Real,
        Reality::Hypothetical => space::Reality::Hypothetical,
        Reality::Fiction => space::Reality::Fiction,
    };
    let protocol = match declared.protocol {
        Way::Observe => Protocol::Observe,
        Way::BlindRound => Protocol::BlindRound,
        Way::Turns => Protocol::Turns { limit: turns },
        Way::DraftCritiqueRevise => Protocol::DraftCritiqueRevise,
    };
    let withdrawal = match declared.withdrawal() {
        Withdrawal::Keep => space::Withdrawal::Keep,
        Withdrawal::RemoveDerived => space::Withdrawal::RemoveDerived,
    };
    let missed = match declared.missed_time {
        MissedTime::Skip => Missed::Skip { after_ms: LATE_MS },
        MissedTime::Once => Missed::Once,
        MissedTime::Each => Missed::CatchUp,
    };
    space::Space::new(&declared.id, reality, protocol)
        .and_then(|space| space.with_withdrawal(withdrawal))
        .map(|space| space.with_missed(missed))
        // Nobody asked for it to go on alone, so it rests with the conversation.
        .map(|space| {
            space.with_running(match declared.run {
                Some(Running::AlwaysOn) => space::Running::AlwaysOn,
                Some(Running::WhenOpen) | None => space::Running::WhenOpen,
            })
        })
        .map_err(|cause| config(format!("the space {}: {}", declared.id, cause.0)))
}

/// Whether the ledger knows this space as real.
pub(crate) async fn is_real(seat: &dyn Commit, owner: &Owner) -> Result<bool, Unsure> {
    let known = Standing::read(seat, owner).await?.reality();
    Ok(known == Some(canon::Reality::Real))
}

/// Put down what a space is before anything happens in it. Doing it again changes nothing. One
/// that was stopped goes on from there, so ask its [`Standing`] first.
pub(crate) async fn open(
    seat: &dyn Commit,
    declared: &psys_contract::core::Space,
    owner: &Owner,
    now: At,
) -> Result<(), Failure> {
    let failed = || {
        let why = format!("cannot open the space {}", declared.id);
        Failure::new(Exit::Session, why)
    };
    let engine = EngineId::Clotho.name();
    seat.start(engine).await.map_err(|_| failed())?;
    let event = psys_kit::core::opened(declared);
    let canon::Event::SpaceOpened(opening) = &event else {
        return Err(failed());
    };
    let holds = |known: &Standing| match &known.opened {
        Some((_, last)) => last == opening && known.ended.is_none(),
        None => false,
    };
    // A later declaration may change what a withdrawal does, and change it back. So each
    // opening follows what came before it.
    put(seat, owner, now, "opened", &event, holds)
        .await
        .map_err(|_| failed())
}

/// Put down one event about a whole space or one of its matters, behind the last one. `holds`
/// says that it is so already.
pub(crate) async fn put(
    seat: &dyn Commit,
    owner: &Owner,
    now: At,
    name: &str,
    event: &canon::Event,
    holds: impl Fn(&Standing) -> bool,
) -> Result<(), Unsure> {
    let failed = || Unsure("the event was not written".into());
    let mut tried = None;
    for _ in 0..50 {
        let known = Standing::read(seat, owner).await?;
        if holds(&known) {
            return Ok(());
        }
        let after = known.last();
        let step = Step {
            engine: EngineId::Clotho.name().into(),
            owner: owner.clone(),
            key: StepKey(format!("{name}/{after}")),
            basis: vec![],
            seen: None,
        };
        let claim = match seat.claim(step, now, 5_000, u8::MAX).await? {
            // Somebody else was faster. Read what they put down, once.
            Claimed::Already if tried == Some(after) => return Ok(()),
            Claimed::Already => {
                tried = Some(after);
                continue;
            }
            Claimed::Yours(claim) | Claimed::GiveUp(claim) => claim,
            Claimed::Held(_) => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                continue;
            }
            Claimed::No(_) => return Err(failed()),
        };
        return match seat.commit(claim, vec![event.proposal(now)]).await? {
            Committed::Written(_) | Committed::Already(_) => Ok(()),
            Committed::Refused(_) => Err(failed()),
        };
    }
    Err(failed())
}

fn watches(core: &CoreDeclaration) -> bool {
    let mut all = core.spaces.iter();
    all.any(|space| (space.reality, space.protocol) == (Reality::Real, Way::Observe))
}

/// Whether a space brings the person something by itself: what changed in the work it watches,
/// or what a room on real work or on a supposition about it came to.
fn brings_news(core: &CoreDeclaration) -> bool {
    let mut all = core.spaces.iter();
    all.any(|space| space.reality != Reality::Fiction)
}

/// News from a watched space or a room within a day, where nobody set a policy. What the person asked to
/// hear at a time of their own is not counted.
const NEWS: u32 = 8;

/// The policy for what only the product declares: check-ins, each at its own rhythm, and news
/// from the work that a space watches or a room talks about. No other contact of that kind.
pub(crate) fn contacts(core: &CoreDeclaration) -> Option<psys_behavior::contacts::Policy> {
    let (check_ins, news) = (&core.rhythm.check_ins, brings_news(core));
    if check_ins.is_empty() && !news {
        return None;
    }
    let daily = |one: &CheckIn| 24_u32.div_ceil(one.every_hours.get());
    let cap = check_ins.iter().map(daily).sum::<u32>() + if news { NEWS } else { 0 };
    policy(cap, !check_ins.is_empty())
}

fn policy(cap: u32, check_ins: bool) -> Option<psys_behavior::contacts::Policy> {
    let policy = serde_json::json!({
        "cap":cap,"window_ms":24 * 60 * 60 * 1000_u64,"first_gap_ms":10 * 60 * 1000_u64,
        "check_ins":check_ins
    });
    psys_behavior::contacts::Policy::parse(&policy.to_string())
}

/// The policy for an agent whose spaces are opened by talking: promises and news from them.
/// Lachesis weighs each piece, and nobody chose a limit, so none holds back what is worth telling.
pub(crate) fn news_alone() -> Option<psys_behavior::contacts::Policy> {
    let policy = serde_json::json!({"cap":u32::MAX,"window_ms":1,"first_gap_ms":1});
    psys_behavior::contacts::Policy::parse(&policy.to_string())
}

#[cfg(test)]
mod tests;
