// SPDX-License-Identifier: AGPL-3.0-only
//! The research documents of this installation, for the memory that learns from them. It reads
//! each version from Git and writes nothing there.
use super::Server;
use crate::{cli::Exit, database, program::Failure};
use psys_cognition::mind::external::documents::{self, Edition};
use psys_kit::exclusions::Exclusions;
use psys_outlets::{At, BoxFuture, Cancel, run::WorkerError};
use psys_storage::forge::{ForgeError, Version};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::{OnceCell, watch};

/// How many versions are looked at together.
const PAGE: i64 = 100;
/// A server that did not answer is asked again after this.
const AGAIN: Duration = Duration::from_secs(60);

pub(crate) struct Library {
    server: OnceCell<Server>,
    exclusions: Exclusions,
    /// The agents of the product. The server names the one that commits before its conversation.
    agents: Vec<String>,
}

fn edition(version: &Version) -> Edition {
    let title = Path::new(&version.path).file_stem();
    Edition {
        number: version.number.unsigned_abs(),
        document: version.document(),
        source: version.source(),
        title: title.map_or_else(|| version.path.clone(), |t| t.to_string_lossy().into()),
        at: At(version.made.unsigned_abs()),
        gone: version.blob.is_none(),
        agent: None,
    }
}

fn unread(error: impl std::fmt::Display) -> WorkerError {
    WorkerError(error.to_string())
}

impl Library {
    pub fn new(exclusions: Exclusions, agents: Vec<String>) -> Arc<Self> {
        Arc::new(Self {
            server: OnceCell::new(),
            exclusions,
            agents,
        })
    }

    async fn server(&self) -> Result<&Server, Failure> {
        self.server.get_or_try_init(Server::open).await
    }

    /// Wakes the workers when a document changed, until the conversation ends.
    pub fn hear(
        self: Arc<Self>,
        wake: &Arc<watch::Sender<()>>,
        cancel: Cancel,
    ) -> impl Future<Output = ()> + Send + 'static {
        let (mut open, wake) = (wake.subscribe(), Arc::downgrade(wake));
        async move {
            let ring = || {
                if let Some(wake) = wake.upgrade() {
                    // Nobody listens any more when the conversation is over.
                    let _ = wake.send(());
                }
            };
            let heard = async {
                loop {
                    if let Ok(server) = self.server().await {
                        // The worker reports what keeps it from reading. This only rings.
                        let _ = server.service.hear(&ring).await;
                    }
                    tokio::time::sleep(AGAIN).await;
                    ring();
                }
            };
            tokio::select! {
                () = heard => {}
                () = cancel.cancelled() => {}
                () = async { while open.changed().await.is_ok() {} } => {}
            }
        }
    }

    /// The agent that made the commit of this version, if one did.
    async fn writer(&self, edition: &Edition) -> Result<Option<String>, ForgeError> {
        let opened = || ForgeError::Invalid("the Git server cannot be opened".into());
        let server = self.server().await.map_err(|_| opened())?;
        let mut db = server.service.connect().await?;
        let forge = &server.service.forge;
        let version = forge.version_of(&db, &edition.source).await?;
        let (at, path) = (Some(&*version.commit), Some(&*version.path));
        let history = forge.history(&mut db, &version.repository, at, path, 1);
        let last = history.await?.into_iter().next();
        Ok(last.and_then(|change| agent(&self.agents, &change.author)))
    }

    async fn text(&self, edition: &Edition) -> Result<Option<String>, ForgeError> {
        let opened = || ForgeError::Invalid("the Git server cannot be opened".into());
        let server = self.server().await.map_err(|_| opened())?;
        let mut db = server.service.connect().await?;
        let forge = &server.service.forge;
        let version = forge.version_of(&db, &edition.source).await?;
        let (repo, path) = (&version.repository, &version.path);
        let found = forge.read(&mut db, repo, path, Some(&version.commit)).await;
        let found = match found {
            // A name that is no UTF-8 is not found again.
            Err(ForgeError::Missing(_)) => return Ok(None),
            found => found?,
        };
        let text = String::from_utf8(found.bytes).ok();
        Ok(text.and_then(|text| self.exclusions.receipt(text)))
    }
}

/// The agent behind the name of an author, which is `mara/CONVERSATION` for a commit that she made.
fn agent(agents: &[String], author: &str) -> Option<String> {
    let (name, _) = author.split_once('/')?;
    agents.iter().find(|agent| *agent == name).cloned()
}

/// Withdraws everything that the memory has from these sources. Git is not asked and does not change.
pub(super) async fn forget(sources: &[String]) -> Result<(), Failure> {
    let setting = std::env::var_os(database::SETTING);
    let sessions = super::home()?.join("sessions");
    let seat = crate::seat::select(&sessions, setting.as_deref(), &mut vec![]).await?;
    for source in sources {
        let gone = seat.withdraw_source(source).await;
        gone.map_err(|_| Failure::new(Exit::Failed, "the withdrawal was not confirmed"))?;
    }
    Ok(())
}

impl documents::Library for Library {
    fn after(&self, number: u64) -> BoxFuture<'_, Result<Vec<Edition>, WorkerError>> {
        Box::pin(async move {
            let server = self.server().await.map_err(|Failure(_, why)| unread(why))?;
            let mut db = server.service.connect().await.map_err(unread)?;
            let after = i64::try_from(number).unwrap_or(i64::MAX);
            let forge = &server.service.forge;
            let all = forge.versions(&mut db, None, after, PAGE).await;
            Ok(all.map_err(unread)?.iter().map(edition).collect())
        })
    }

    fn open<'a>(
        &'a self,
        edition: &'a Edition,
    ) -> BoxFuture<'a, Result<Option<String>, WorkerError>> {
        Box::pin(async move { self.text(edition).await.map_err(unread) })
    }

    fn agent<'a>(
        &'a self,
        edition: &'a Edition,
    ) -> BoxFuture<'a, Result<Option<String>, WorkerError>> {
        Box::pin(async move { self.writer(edition).await.map_err(unread) })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_commit_of_an_agent_is_told_from_one_of_a_person() {
        let agents = ["mara".to_owned()];
        let agent = |author| super::agent(&agents, author);
        assert_eq!(agent("mara/s17-4"), Some("mara".into()));
        for person in ["Ada", "mara", "Ada/Bo", ""] {
            assert_eq!(agent(person), None, "{person}");
        }
    }
}
