// SPDX-License-Identifier: AGPL-3.0-only
//! Keep a repository in step with one on another host, and use the checks that
//! run there. Only a person's command reaches this. The repositories here work
//! the same without it.
use super::{Server, failed, git, home, run};
use crate::program::Failure;
use psys_git_sync::{
    checkout::Checkout,
    github::{GitHub, Offer, OfferError},
    journal::Journal,
    landing::{CheckState, Host as _},
    mirror::{self, Standing},
};
use psys_storage::forge::{Ask, Caller, Pull};
use std::{collections::BTreeMap, env, fs, path::PathBuf};

const REMOTE: &str = "outside";
/// Commits that someone made on the other host while there were new ones here.
const APART: &str = "outside/";

/// Where a repository has its counterpart.
struct Place {
    repo: String,
    /// What Git connects to.
    url: String,
    /// The owner and repository on GitHub.
    github: Option<(String, String)>,
}

impl Place {
    fn new(repo: &str, outside: &str) -> Result<Self, Failure> {
        let plain = |part: &str| {
            let good = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
            !part.is_empty() && !part.starts_with(['-', '.']) && part.bytes().all(good)
        };
        let short = outside
            .strip_prefix("https://github.com/")
            .or_else(|| outside.strip_prefix("git@github.com:"))
            .unwrap_or(outside);
        let short = short.strip_suffix(".git").unwrap_or(short);
        let github = match short.split_once('/') {
            Some((owner, name)) if plain(owner) && plain(name) => {
                Some((owner.to_owned(), name.to_owned()))
            }
            _ => None,
        };
        let url = match &github {
            Some((owner, name)) if short == outside => {
                format!("https://github.com/{owner}/{name}.git")
            }
            _ => outside.to_owned(),
        };
        let login = |rest: &str| {
            let host = rest.split('/').next().unwrap_or_default();
            host.contains('@')
        };
        if url
            .split_once("://")
            .is_some_and(|(scheme, rest)| scheme != "ssh" && login(rest))
        {
            let why = "leave the sign-in out of the address. Git asks its own keychain";
            return Err(failed(why));
        }
        if url.starts_with('-') || (github.is_none() && !url.contains([':', '/'])) {
            return Err(failed(format!(
                "{outside} is no OWNER/REPOSITORY or address"
            )));
        }
        Ok(Self {
            repo: repo.to_owned(),
            url,
            github,
        })
    }

    fn host(&self) -> Result<GitHub, Failure> {
        let (owner, name) = self.github.as_ref().ok_or_else(|| {
            failed("pull requests and checks work with a repository on GitHub only")
        })?;
        let api = env::var("PSYCHE_GITHUB_API");
        let api = api.unwrap_or_else(|_| "https://api.github.com".into());
        GitHub::new(&api, owner, name, token()?).map_err(failed)
    }
}

/// The person's sign-in to GitHub, from the environment or its own program.
fn token() -> Result<String, Failure> {
    for name in ["PSYCHE_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"] {
        if let Some(token) = env::var(name).ok().filter(|token| !token.is_empty()) {
            return Ok(token);
        }
    }
    let asked = std::process::Command::new("gh")
        .args(["auth", "token"])
        .output();
    let token = asked.ok().filter(|out| out.status.success());
    let token = token.and_then(|out| String::from_utf8(out.stdout).ok());
    token
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty())
        .ok_or_else(|| failed("sign in with gh auth login, or set PSYCHE_GITHUB_TOKEN"))
}

/// A repository with a counterpart elsewhere. One program at a time can hold it.
pub(super) struct Outside<'a> {
    server: &'a Server,
    caller: &'a Caller,
    place: Place,
    /// What goes back and forth, apart from the repositories that count.
    dir: PathBuf,
    /// Kept beside it and out of every backup. What went out stays out after a
    /// restore.
    journal: Journal,
}

/// Name or remove the counterpart.
pub(super) async fn link(server: &Server, repo: &str, to: Option<&str>) -> Result<(), Failure> {
    if let Some(to) = to {
        Place::new(repo, to)?;
    }
    let db = server.service.connect().await.map_err(failed)?;
    server
        .service
        .forge
        .link(&db, repo, to)
        .await
        .map_err(failed)
}

impl<'a> Outside<'a> {
    pub async fn open(server: &'a Server, caller: &'a Caller, repo: &str) -> Result<Self, Failure> {
        let db = server.service.connect().await.map_err(failed)?;
        let found = server.service.forge.repository(&db, repo).await;
        let to = found.map_err(failed)?.outside.ok_or_else(|| {
            failed(format!(
                "{repo} has no counterpart; add one with psyche git link"
            ))
        })?;
        let place = Place::new(repo, &to)?;
        let root = home()?.join("git-outside");
        let dir = root.join(format!("{repo}.git"));
        // Held before anything else, so that two programs never prepare at once.
        let journal = Journal::open(&root.join(format!("{repo}.jsonl"))).map_err(failed)?;
        if !dir.try_exists()? {
            fs::create_dir_all(&dir)?;
            git(&dir, &["init", "--quiet", "--bare"])
                .await
                .map_err(failed)?;
        }
        let known = run(&dir, &["remote", "set-url", REMOTE, &place.url]).await?;
        if !known.status.success() {
            let add = ["remote", "add", REMOTE, &place.url];
            git(&dir, &add).await.map_err(failed)?;
        }
        Ok(Self {
            server,
            caller,
            place,
            dir,
            journal,
        })
    }

    /// Bring one branch in step and say how it stands.
    pub async fn sync(&mut self, branch: Option<&str>) -> Result<String, Failure> {
        let (forge, repo) = (&self.server.service.forge, self.place.repo.clone());
        let mut db = self.server.service.connect().await.map_err(failed)?;
        let trunk = forge.repository(&db, &repo).await.map_err(failed)?.trunk;
        let branch = branch.unwrap_or(&trunk).to_owned();
        let here = forge.branches(&mut db, &repo).await.map_err(failed)?;
        let ours = here.into_iter().find(|(name, _)| *name == branch);
        let ours = ours.map(|(_, commit)| commit);
        if let Some(ours) = &ours {
            let source = forge.folder(&mut db, &repo).await.map_err(failed)?;
            let source = std::path::absolute(source)?;
            let source = source.to_string_lossy();
            let to = format!("+{ours}:refs/heads/{branch}");
            let args = ["fetch", "--quiet", "--no-tags", "--", &source, &to];
            git(&self.dir, &args).await.map_err(failed)?;
        }
        let checkout = Checkout::open(&self.dir, REMOTE).map_err(failed)?;
        let place = self.place.url.clone();
        let (journal, name) = (&mut self.journal, branch.clone());
        let standing = tokio::task::block_in_place(|| {
            mirror::sync(&checkout, journal, &place, &name, ours.as_deref())
        });
        let mut take = async |branch: &str, commit: &str| {
            let (dir, caller) = (&self.dir, self.caller);
            let taken = forge.take(&mut db, caller, &repo, branch, dir, commit);
            taken.await.map_err(failed)
        };
        Ok(match standing.map_err(failed)? {
            Standing::Same(commit) => format!("{branch} is the same on both sides, at {commit}"),
            Standing::Sent { commit, .. } => format!("sent {branch} at {commit}"),
            Standing::Ahead(theirs) => {
                take(&branch, &theirs).await?;
                format!("took in {branch} at {theirs}")
            }
            Standing::Apart { theirs, .. } => {
                let kept = format!("{APART}{branch}");
                take(&kept, &theirs).await?;
                return Err(failed(format!(
                    "both sides of {branch} have new commits, and nothing was sent. Theirs are on \
                     {kept} now. Merge them with psyche git pull open {repo} {kept} TITLE --base \
                     {branch}, then sync again"
                )));
            }
            Standing::Refused(why) => return Err(failed(format!("nothing was sent: {why}"))),
            Standing::Unknown(why) => {
                return Err(failed(format!(
                    "nobody knows whether {branch} arrived: {why}. Sync again to find out"
                )));
            }
        })
    }

    async fn pull(&self, number: i64) -> Result<(Pull, String), Failure> {
        let mut db = self.server.service.connect().await.map_err(failed)?;
        let found = self
            .server
            .service
            .forge
            .pull(&mut db, &self.place.repo, number);
        let pull = found.await.map_err(failed)?;
        let head = pull.head.clone();
        let head = head.ok_or_else(|| failed(format!("branch {} is gone", pull.branch)))?;
        Ok((pull, head))
    }

    /// Offer a pull request on GitHub too, so that its checks run there.
    pub async fn publish(
        &mut self,
        number: i64,
        confirmed_absent: Option<u64>,
    ) -> Result<String, Failure> {
        let host = self.place.host()?;
        let (before, _) = self.pull(number).await?;
        self.sync(Some(&before.branch)).await?;
        // Sync can fast-forward the local branch to a newer outside commit.
        let (pull, head) = self.pull(number).await?;
        let offer = Offer {
            branch: &pull.branch,
            commit: &head,
            into: &pull.base,
            title: &pull.issue.title,
            body: &pull.issue.body,
        };
        let opened = host
            .offer_after(&mut self.journal, &self.place.url, &offer, confirmed_absent)
            .await;
        let there = opened.map_err(|error| match error {
            OfferError::Unconfirmed { id } => failed(format!(
                "check GitHub for open and closed pull requests from {}. Only if none was created, repeat publish with --confirmed-absent {id}", pull.branch
            )),
            other => failed(other),
        })?;
        let (owner, name) = self.place.github.as_ref().expect("its host was found");
        let note = format!("https://github.com/{owner}/{name}/pull/{there}");
        if !pull.issue.remarks.iter().any(|remark| remark.body == note) {
            let repo = self.place.repo.clone();
            let text = note.clone();
            let ask = Ask::Comment { repo, number, text };
            let said = self.server.service.ask(self.caller, ask).await;
            said.map_err(failed)?;
        }
        Ok(note)
    }

    /// Record what the checks on GitHub say about the commit of a pull request.
    /// Returns those that have not ended.
    pub async fn checks(&self, number: i64) -> Result<(usize, Vec<String>), Failure> {
        let (_, head) = self.pull(number).await?;
        let runs = self.place.host()?.checks(&head).await.map_err(failed)?;
        let mut newest = BTreeMap::new();
        for run in runs.into_iter().filter(|run| run.commit == head) {
            let key = (run.name.clone(), run.source.clone());
            let known = newest.entry(key).or_insert_with(|| run.clone());
            if run.order > known.order {
                *known = run;
            }
        }
        // Two services can use one name. The worst of them counts.
        let mut named: BTreeMap<String, Vec<CheckState>> = BTreeMap::new();
        for run in newest.into_values() {
            named.entry(run.name).or_default().push(run.state);
        }
        let db = self.server.service.connect().await.map_err(failed)?;
        let forge = &self.server.service.forge;
        let (mut recorded, mut waiting) = (0, Vec::new());
        for (name, states) in named {
            let failed_there = states.contains(&CheckState::Failed);
            if !failed_there && states.contains(&CheckState::Pending) {
                // A new run replaces what the last one found.
                let known = format!("github/{name}");
                let gone = forge.drop_check(&db, &self.place.repo, &head, &known);
                gone.await.map_err(failed)?;
                waiting.push(name);
                continue;
            }
            let ask = Ask::Check {
                repo: self.place.repo.clone(),
                commit: head.clone(),
                name: format!("github/{name}"),
                passed: !failed_there,
                detail: String::new(),
            };
            let done = self.server.service.ask(self.caller, ask).await;
            done.map_err(failed)?;
            recorded += 1;
        }
        Ok((recorded, waiting))
    }
}

#[cfg(test)]
#[test]
fn an_address_carries_no_sign_in() {
    let place = |to| Place::new("app", to).ok();
    let github = Some(("harbor".to_owned(), "log".to_owned()));
    for (to, url) in [
        ("harbor/log", "https://github.com/harbor/log.git"),
        (
            "https://github.com/harbor/log",
            "https://github.com/harbor/log",
        ),
        (
            "git@github.com:harbor/log.git",
            "git@github.com:harbor/log.git",
        ),
    ] {
        let found = place(to).unwrap();
        assert_eq!((found.url.as_str(), &found.github), (url, &github));
    }
    for to in [
        "/srv/log.git",
        "ssh://git@example.org/log",
        "https://example.org/a/b.git",
    ] {
        assert!(
            place(to).is_some_and(|found| found.github.is_none()),
            "{to}"
        );
    }
    for to in [
        "https://me:word@example.org/log",
        "https://git@github.com/harbor/log",
        "log",
        "-x",
    ] {
        assert!(place(to).is_none(), "{to}");
    }
}
