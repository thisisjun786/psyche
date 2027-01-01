// SPDX-License-Identifier: AGPL-3.0-only
//! Opens the declared spaces and gives each what it runs on: the folder to an observer, and to
//! a room its members, their voices from Lachesis and the questions that wait for it.
use super::{VILLAGE, config, folder::Folder, open, owner, question::Questions, space};
use crate::{pieria::people::Cast, program::Failure};
use psys_contract::core::Space;
use psys_kit::exclusions::Exclusions;
use psys_outlets::{
    At, Owner,
    commit::Commit,
    run::{CallProfile, WorkerError},
};
use psys_world::{
    life::ledger::Rules,
    space::{Kernel, Observer, Protocol, Room},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) struct Ground<'a> {
    pub seat: Arc<dyn Commit>,
    /// Who the conversation is with.
    pub home: &'a Owner,
    pub members: Vec<String>,
    pub cast: &'a Cast,
    pub profile: CallProfile,
    /// Holds `spaces/<id>.json` for each space.
    pub files: PathBuf,
    /// The folder of the conversation, if the agent may read it.
    pub folder: Option<&'a Path>,
    pub exclusions: Exclusions,
}

impl Ground<'_> {
    /// Each space gets its own stream, and its first record says what it is. Returns how many
    /// have something to do here besides the village, which has a worker of its own.
    pub async fn attach(
        &self,
        kernel: &mut Kernel,
        spaces: &[Space],
        now: At,
    ) -> Result<usize, Failure> {
        let mut running = 0;
        for declared in spaces {
            let id = &declared.id;
            let owner = owner(id, self.home)?;
            open(self.seat.as_ref(), declared, &owner, now).await?;
            if id == VILLAGE {
                continue;
            }
            let space = space(declared, Rules::default().turns)?;
            let refused = |error: WorkerError| config(format!("the space {id}: {}", error.0));
            let (seat, stream) = (self.seat.clone(), owner.clone());
            let attached = if space.protocol() == Protocol::Observe {
                let Some(folder) = self.folder else {
                    crate::report()(&format!(
                        "the space {id} sees nothing, because the agent may not read files"
                    ));
                    continue;
                };
                let around = Arc::new(Folder::new(folder, self.exclusions.clone()));
                let worker = Observer::new(space.clone(), stream, seat, around);
                kernel.attach(space, true, owner, worker.map_err(refused)?)
            } else {
                let members = self.members.clone();
                let questions = Questions::new(&self.files, id, self.home.clone(), members.clone());
                let profile = self.profile.clone();
                let agenda = Arc::new(questions);
                let room = Room::new(space.clone(), stream, members, seat, profile, agenda);
                let voices = Arc::new(self.cast.voices(Default::default(), None));
                kernel.attach(
                    space,
                    true,
                    owner,
                    room.map_err(refused)?.with_voices(voices),
                )
            };
            attached.map_err(refused)?;
            running += 1;
        }
        Ok(running)
    }
}

/// What can be told to be wrong before anything starts.
pub(crate) fn check(spaces: &[Space], members: usize) -> Result<(), Failure> {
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
        if declared.protocol.calls_a_model() && members < 2 {
            return Err(config(format!(
                "the space {id} needs two or more agents in the product"
            )));
        }
    }
    Ok(())
}
