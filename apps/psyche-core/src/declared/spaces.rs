// SPDX-License-Identifier: AGPL-3.0-only
//! Opens the declared spaces and gives each what it runs on: the folder to an observer, and to
//! a room its members, their voices from Lachesis and the questions that wait for it.
use super::{
    VILLAGE, config,
    documents::Documents,
    folder::Folder,
    limits::Allowed,
    open, owner,
    question::Questions,
    space,
    standing::{Gate, Gated, Handing, Nothing, Standing},
};
use crate::{clotho::opened::Opened, live::tiers::Members, pieria::people::Cast, program::Failure};
use psys_contract::core::{Link, Space};
use psys_kit::exclusions::Exclusions;
use psys_outlets::{
    At, Owner,
    canon::Ending,
    commit::Commit,
    run::{CallProfile, WorkerError},
};
use psys_runtime::drive::receipts::FileReceipts;
use psys_world::{
    life::ledger::Rules,
    space::{
        self as world, Agenda, Concluded, Kernel, Linked, Minutes, Observer, Protocol, Reality,
        Room, Upstream,
        board::{Board, Reader, Sieve},
    },
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};
use tokio::sync::{Notify, watch};

/// What was attached besides the village, which has a worker of its own.
#[derive(Default)]
pub(crate) struct Attached {
    /// How many spaces have something to do here.
    pub running: usize,
    /// Those that watch real work, each with its stream.
    /// The bell rings when something landed on its board.
    pub watching: Vec<(world::Space, Owner, Arc<Notify>)>,
    /// The rooms on real work, or on a supposition about it. What they come to is news for the
    /// person. The bell rings when a matter is over.
    pub meeting: Vec<(world::Space, Owner, Arc<Minutes>, Arc<Notify>)>,
    /// Those that somebody stopped or forgot. Nothing of them is news any more.
    pub ended: Vec<String>,
}

pub(crate) struct Ground<'a> {
    pub seat: Arc<dyn Commit>,
    /// Who the conversation is with.
    pub home: &'a Owner,
    pub members: Vec<String>,
    pub cast: &'a Cast,
    pub profile: CallProfile,
    /// The models that single members have of their own.
    pub models: &'a Members,
    /// For a meeting that is held, in a life of its own.
    pub meetings: CallProfile,
    /// Holds `spaces/<id>.json` for each space.
    pub files: PathBuf,
    /// The folder of the conversation, if the agent may read it.
    pub folder: Option<&'a Path>,
    pub exclusions: Exclusions,
    /// Who looks at a changed document before the background model does.
    pub sieve: Option<Arc<dyn Sieve>>,
    /// What one space hands to another.
    pub links: &'a [Link],
    /// What every model call used, for the spaces with a limit.
    pub receipts: Arc<FileReceipts>,
    /// Wakes the other spaces when one of them has something to hand on.
    pub wake: Weak<watch::Sender<()>>,
    /// What those are for that somebody opened by talking.
    pub briefs: &'a [Opened],
    /// Spaces that follow the folder of the conversation already.
    pub peers: &'a [(world::Space, Owner)],
}

/// A space that others can have something from.
struct Source {
    space: world::Space,
    upstream: Arc<dyn Upstream>,
}

impl Ground<'_> {
    /// Each space gets its own stream, and its first record says what it is. `spaces` stand in
    /// the order of their links.
    pub async fn attach(
        &self,
        kernel: &mut Kernel,
        spaces: &[Space],
        now: At,
    ) -> Result<Attached, Failure> {
        let mut all = Attached::default();
        let mut sources = BTreeMap::<&str, Source>::new();
        let mut boards = self.peers.to_vec();
        for declared in spaces {
            let id = &declared.id;
            let owner = owner(id, self.home)?;
            let known = Standing::read(self.seat.as_ref(), &owner).await;
            let known = known.map_err(|cause| config(format!("the space {id}: {}", cause.0)))?;
            match known.ended {
                Some((_, Ending::Forgotten)) => {
                    all.ended.push(id.clone());
                    continue;
                }
                // It rests behind its gate, and only the person starts it again.
                Some((_, Ending::Stopped)) => all.ended.push(id.clone()),
                None => open(self.seat.as_ref(), declared, &owner, now).await?,
            }
            if id == VILLAGE {
                continue;
            }
            let space = space(declared, Rules::default().turns)?;
            let refused = |error: WorkerError| config(format!("the space {id}: {}", error.0));
            let (seat, stream) = (self.seat.clone(), owner.clone());
            let bell = Arc::new(Notify::new());
            let ring = self.ring(id, bell.clone());
            let attached = if space.protocol() == Protocol::Observe {
                let Some(folder) = self.folder else {
                    crate::report()(&format!(
                        "the space {id} sees nothing, because the agent may not read files"
                    ));
                    continue;
                };
                let other = self.brief(id).and_then(|one| one.brief.folder.as_deref());
                let other = other.map(Path::new).filter(|other| *other != folder);
                let folder = other.unwrap_or(folder);
                let around = Arc::new(Folder::new(folder, self.exclusions.clone()));
                let watch = Observer::new(space.clone(), stream.clone(), seat.clone(), around);
                let watch = watch.map_err(refused)?;
                if space.reality() != Reality::Real {
                    // Nothing that is real enters a story as its material.
                    self.attach_one(kernel, space, owner, watch)
                } else {
                    let found = Arc::new(Documents::new(folder, self.exclusions.clone()));
                    let profile = self.profile.clone();
                    let (at, of) = (space.clone(), stream.clone());
                    let board = Board::new(at, of, seat.clone(), watch, found, profile);
                    let mut board = board.map_err(refused)?.on_landed(ring);
                    if let Some(sieve) = &self.sieve {
                        board = board.with_sieve(sieve.clone());
                    }
                    // They watch the same folder, so one of them reads a change for all.
                    for (space, stream) in boards.iter().filter(|_| other.is_none()) {
                        let peer = Reader::new(
                            world::Space::clone(space),
                            Owner::clone(stream),
                            seat.clone(),
                        );
                        board = board.with_peer(peer);
                    }
                    let gate = Gate::new(seat.clone(), stream.clone());
                    let upstream = Reader::new(space.clone(), stream.clone(), seat);
                    let source = Source {
                        space: space.clone(),
                        upstream: Arc::new(Handing { upstream, gate }),
                    };
                    sources.insert(id, source);
                    if other.is_none() {
                        boards.push((space.clone(), stream.clone()));
                    }
                    all.watching.push((space.clone(), stream, bell));
                    self.attach_one(kernel, space, owner, board)
                }
            } else if let Some(living) = self.life(&space, &stream)? {
                self.attach_one(kernel, space, owner, living)
            } else {
                let members = self.members.clone();
                let agenda = match self.brief(id) {
                    Some(one) => {
                        let matter = one.matter(&members);
                        Arc::new(Vec::from_iter(matter)) as Arc<dyn Agenda>
                    }
                    None => self.agenda(id, &sources, &all.ended),
                };
                let profile = self.profile.clone();
                let seat = seat.clone();
                let room = Room::new(
                    space.clone(),
                    stream.clone(),
                    members,
                    seat.clone(),
                    profile,
                    agenda.clone(),
                );
                let voices = Arc::new(self.cast.voices(Default::default(), None));
                let room = room.map_err(refused)?.with_voices(voices);
                let room = room.with_profiles(self.models.of(id)).map_err(refused)?;
                let mut room = room.with_names(self.cast.names());
                if let Some(chair) = self.cast.chair(id) {
                    room = room.with_floor(Arc::new(chair));
                }
                // A story stays where it is told.
                if space.reality() != Reality::Fiction {
                    let minutes = || Minutes::new(space.clone(), stream.clone(), seat.clone());
                    let told = Arc::new(minutes().with_agenda(agenda.clone()));
                    let gate = Gate::new(seat.clone(), stream.clone());
                    let upstream = Concluded::new(id, minutes(), agenda);
                    let source = Source {
                        space: space.clone(),
                        upstream: Arc::new(Handing { upstream, gate }),
                    };
                    sources.insert(id, source);
                    all.meeting
                        .push((space.clone(), stream.clone(), told, bell));
                    room = room.on_ended(ring);
                }
                self.attach_one(kernel, space, owner, room)
            };
            attached.map_err(refused)?;
            let stream = super::owner(id, self.home)?;
            hold(kernel, declared, self.receipts.clone(), stream).map_err(refused)?;
            all.running += 1;
        }
        Ok(all)
    }

    fn brief(&self, id: &str) -> Option<&Opened> {
        self.briefs.iter().find(|one| one.brief.id == id)
    }

    /// Every space asks the ledger first whether somebody ended it.
    fn attach_one(
        &self,
        kernel: &mut Kernel,
        space: world::Space,
        owner: Owner,
        worker: impl psys_outlets::run::Worker + 'static,
    ) -> Result<(), WorkerError> {
        let worker = Gated::new(worker, self.seat.clone(), owner.clone());
        kernel.attach(space, true, owner, worker)
    }

    /// Tells whoever reads the records of this space, and the spaces it hands something to.
    fn ring(&self, id: &str, bell: Arc<Notify>) -> impl Fn() + Send + Sync + 'static {
        let hands_on = self.links.iter().any(|link| link.from == *id);
        let wake = self.wake.clone();
        move || {
            bell.notify_one();
            if let Some(wake) = wake.upgrade().filter(|_| hands_on) {
                // Nobody listens once the conversation is over.
                let _ = wake.send(());
            }
        }
    }

    /// What a room is asked: the questions in its file, and whatever a link brings.
    fn agenda(
        &self,
        id: &str,
        sources: &BTreeMap<&str, Source>,
        ended: &[String],
    ) -> Arc<dyn Agenda> {
        let members = self.members.clone();
        let own = Questions::new(&self.files, id, self.home.clone(), members);
        let mut linked = Linked::new(id, Arc::new(own));
        for link in self.links.iter().filter(|link| link.to == *id) {
            if let Some(source) = sources.get(link.from.as_str()) {
                linked = linked.from(source.space.id(), &link.asks, source.upstream.clone());
            } else if ended.contains(&link.from) {
                // What a forgotten one handed on stands no more. One that is off only rests.
                linked = linked.from(&link.from, &link.asks, Arc::new(Nothing));
            }
        }
        Arc::new(linked)
    }

    /// The people who live in a space, if its file describes some.
    fn life(
        &self,
        space: &world::Space,
        stream: &Owner,
    ) -> Result<Option<psys_world::life::Living>, Failure> {
        if !lives(space) {
            return Ok(None);
        }
        let seat = self.seat.clone();
        let told = self.brief(space.id()).map(|one| &one.brief.people);
        let living = match told {
            Some(None) => return Ok(None),
            Some(Some(people)) => {
                crate::clotho::told(people, space, stream, seat, &self.profile, self.cast).map(Some)
            }
            None => crate::clotho::life(&self.files, space, stream, seat, &self.profile, self.cast),
        };
        let living = living.map_err(|why| config(format!("the space {}: {why}", space.id())))?;
        let Some(living) = living else {
            return Ok(None);
        };
        let living = living.with_meetings(self.meetings.clone());
        let living = living.with_profiles(self.models.of(space.id()));
        let refused = |why: WorkerError| config(format!("the space {}: {}", space.id(), why.0));
        living.map(Some).map_err(refused)
    }
}

/// Holds back a space by the limit that the product gave it, if any.
pub(crate) fn hold(
    kernel: &mut Kernel,
    declared: &Space,
    receipts: Arc<FileReceipts>,
    stream: Owner,
) -> Result<(), WorkerError> {
    match declared.limit {
        Some(limit) => kernel.allow(
            &declared.id,
            Arc::new(Allowed::new(limit, receipts, stream)),
        ),
        None => Ok(()),
    }
}

/// Only a story told in turns has a life. Any other room takes questions from its file.
pub(crate) fn lives(space: &world::Space) -> bool {
    space.reality() == Reality::Fiction && matches!(space.protocol(), Protocol::Turns { .. })
}

/// What can be told to be wrong before anything starts.
pub(crate) fn check(spaces: &[Space], members: &[String]) -> Result<(), Failure> {
    use psys_contract::core::{Protocol as Way, Reality, Withdrawal};
    for declared in spaces {
        let id = &declared.id;
        if id == VILLAGE {
            if (declared.reality, declared.protocol) != (Reality::Fiction, Way::Turns) {
                return Err(config("the space village is fiction and runs in turns"));
            }
            // Its life goes on from what happened, so an event cannot fall with its cause.
            if declared.withdrawal() != Withdrawal::Keep {
                return Err(config(
                    "the space village keeps its events, so its withdrawal is keep",
                ));
            }
            continue;
        }
        space(declared, Rules::default().turns)?;
        if let Some(id) = declared.models.keys().find(|id| !members.contains(id)) {
            return Err(config(format!(
                "the space {} names a model for {id}, who is not in the product",
                declared.id
            )));
        }
        if declared.protocol.calls_a_model() && members.len() < 2 {
            return Err(config(format!(
                "the space {id} needs two or more agents in the product"
            )));
        }
    }
    Ok(())
}
