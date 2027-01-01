// SPDX-License-Identifier: AGPL-3.0-only
//! Pull requests, checks and merges on GitHub or a GitHub Enterprise server.
use crate::journal::{Act, Ending, Journal, JournalError, Kind};
use crate::landing::{CheckRun, CheckState, Host, HostError, Proposal, ProposalState};
use reqwest::{Client, Method, StatusCode, Url};
use serde::{Deserialize, de::DeserializeOwned};
use std::time::Duration;

const PAGE: usize = 100;

/// One repository. The ID of a proposal is the number of a pull request.
pub struct GitHub {
    client: Client,
    owner: String,
    /// Ends in `/repos/<owner>/<repository>/`.
    base: Url,
    token: String,
}

#[derive(Deserialize)]
struct Pull {
    state: String,
    merged: bool,
    merge_commit_sha: Option<String>,
    head: Side,
    base: Side,
}

#[derive(Deserialize)]
struct Side {
    sha: String,
    #[serde(rename = "ref")]
    name: String,
}

#[derive(Deserialize)]
struct Runs {
    check_runs: Vec<Run>,
}

#[derive(Deserialize)]
struct Run {
    id: u64,
    name: String,
    head_sha: String,
    conclusion: Option<String>,
    app: Option<App>,
}

#[derive(Deserialize)]
struct App {
    slug: String,
}

#[derive(Deserialize)]
struct Status {
    id: u64,
    context: String,
    state: String,
}

#[derive(Deserialize)]
struct Merged {
    sha: String,
    merged: bool,
}

#[derive(Deserialize)]
struct Numbered {
    number: u64,
    head: Option<Head>,
}

#[derive(Deserialize)]
struct Head {
    sha: String,
}

/// What a pull request offers.
pub struct Offer<'a> {
    pub branch: &'a str,
    /// The commit the branch is at there.
    pub commit: &'a str,
    pub into: &'a str,
    pub title: &'a str,
    pub body: &'a str,
}

#[derive(Debug, thiserror::Error)]
pub enum OfferError {
    #[error("pull request attempt {id} is still unconfirmed")]
    Unconfirmed { id: u64 },
    #[error("no matching pending pull request attempt")]
    NoPendingAttempt,
    #[error(transparent)]
    Host(#[from] HostError),
    #[error(transparent)]
    Journal(#[from] JournalError),
    #[error("pull request #{number} was opened, but could not be recorded: {source}")]
    Opened { number: u64, source: JournalError },
}

#[derive(Deserialize)]
struct Problem {
    message: String,
}

impl GitHub {
    /// `api` is `https://api.github.com` or `https://<host>/api/v3`. The token
    /// is sent to that address alone and never appears in an error.
    ///
    /// # Errors
    /// Fails if a part of the address is not valid.
    pub fn new(api: &str, owner: &str, repository: &str, token: String) -> Result<Self, HostError> {
        let invalid = || HostError::Refused("the address of the repository is not valid".into());
        for part in [owner, repository] {
            if !crate::name(part) {
                return Err(invalid());
            }
        }
        let base = format!("{}/repos/{owner}/{repository}/", api.trim_end_matches('/'));
        let client = crate::http()
            .timeout(Duration::from_secs(60))
            // A redirect could carry the token elsewhere.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("psyche")
            .build()
            .map_err(|_| invalid())?;
        Ok(Self {
            client,
            owner: owner.into(),
            base: Url::parse(&base).map_err(|_| invalid())?,
            token,
        })
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<reqwest::Response, HostError> {
        let url = self
            .base
            .join(path)
            .map_err(|_| HostError::Refused("the address is not valid".into()))?;
        let mut request = self
            .client
            .request(method, url)
            .bearer_auth(&self.token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28");
        if let Some(body) = body {
            request = request.json(&body);
        }
        let answer = request.send().await.map_err(unclear)?;
        let status = answer.status();
        if status.is_success() {
            return Ok(answer);
        }
        let message = answer.json::<Problem>().await.map_or_else(
            |_| String::new(),
            |problem| format!(": {}", problem.message),
        );
        let text = format!("GitHub answered {}{message}", status.as_u16());
        // A server error can follow a merge that went through.
        Err(
            if status.is_client_error() && status != StatusCode::REQUEST_TIMEOUT {
                HostError::Refused(text)
            } else {
                HostError::Unclear(text)
            },
        )
    }

    /// The open pull request that offers `branch` to `into`.
    ///
    /// # Errors
    /// Fails if GitHub does not answer.
    pub async fn pull_of(&self, branch: &str, into: &str) -> Result<Option<u64>, HostError> {
        Ok(self
            .latest_pull(branch, into, "open")
            .await?
            .map(|pull| pull.number))
    }

    async fn latest_pull(
        &self,
        branch: &str,
        into: &str,
        state: &str,
    ) -> Result<Option<Numbered>, HostError> {
        let mut url = self.base.clone();
        url.query_pairs_mut()
            .append_pair("state", state)
            .append_pair("sort", "created")
            .append_pair("direction", "desc")
            .append_pair("per_page", "1")
            .append_pair("head", &format!("{}:{branch}", self.owner))
            .append_pair("base", into);
        let path = format!("pulls?{}", url.query().unwrap_or_default());
        let found: Vec<Numbered> = self.read(&path).await?;
        Ok(found.into_iter().next())
    }

    /// Open a pull request and return its number, or the number of the one that
    /// is open already. GitHub is asked first, so repeating a call whose answer
    /// was lost never opens a second one. Recovery returns the original
    /// number even if someone has since closed that pull request.
    ///
    /// # Errors
    /// [`HostError::Unclear`] means that it may have been opened. Call again.
    pub async fn offer(
        &self,
        journal: &mut Journal,
        place: &str,
        offer: &Offer<'_>,
    ) -> Result<u64, OfferError> {
        self.offer_after(journal, place, offer, None).await
    }

    /// Like [Self::offer], with the ID of an earlier attempt that the caller
    /// independently confirmed never opened a pull request. A matching pull
    /// on the host still takes precedence over that confirmation.
    ///
    /// # Errors
    /// Refuses stale confirmations. Other errors are as for [Self::offer].
    pub async fn offer_after(
        &self,
        journal: &mut Journal,
        place: &str,
        offer: &Offer<'_>,
        confirmed_absent: Option<u64>,
    ) -> Result<u64, OfferError> {
        let pending = journal.unsettled(place).into_iter().find(|(_, act)| {
            act.kind == Kind::OpenPull
                && act.branch == offer.branch
                && act.before.as_deref() == Some(offer.into)
        });
        if let Some(expected) = confirmed_absent
            && pending.as_ref().map(|(id, _)| *id) != Some(expected)
        {
            return Err(OfferError::NoPendingAttempt);
        }
        if let Some((id, act)) = pending {
            let latest = self.latest_pull(offer.branch, offer.into, "all").await?;
            let found = latest.filter(|pull| match journal.previous_pull(id) {
                Some(previous) => pull.number > previous,
                // A journal from before the baseline was recorded has only the commit.
                None => pull
                    .head
                    .as_ref()
                    .is_some_and(|head| head.sha == act.commit),
            });
            if let Some(pull) = found {
                return record_opened(journal, id, pull.number);
            }
            // The list can lag the POST. Absence alone cannot authorize a second one.
            if confirmed_absent.is_none() {
                return Err(OfferError::Unconfirmed { id });
            }
            journal.end(id, Ending::DidNotHappen)?;
        }
        if let Some(number) = self.pull_of(offer.branch, offer.into).await? {
            return Ok(number);
        }
        // A branch can be reused, even at the very same commit. Remember
        // which closed pulls already existed before this attempt.
        let previous = self
            .latest_pull(offer.branch, offer.into, "all")
            .await?
            .map_or(0, |pull| pull.number);
        let act = Act {
            kind: Kind::OpenPull,
            place: place.into(),
            branch: offer.branch.into(),
            before: Some(offer.into.into()),
            commit: offer.commit.into(),
        };
        let id = journal.begin_after(act, Some(previous))?;
        let body = serde_json::json!({
            "title": offer.title, "body": offer.body, "head": offer.branch, "base": offer.into,
        });
        let opened = match self.call(Method::POST, "pulls", Some(body)).await {
            Ok(answer) => answer.json::<Numbered>().await.map_err(unclear),
            Err(error) => Err(error),
        };
        match opened {
            Ok(pull) => record_opened(journal, id, pull.number),
            Err(refused @ HostError::Refused(_)) => {
                journal.end(id, Ending::DidNotHappen)?;
                Err(refused.into())
            }
            // The answer was lost, not necessarily the pull request.
            Err(lost) => match self.latest_pull(offer.branch, offer.into, "all").await {
                Ok(Some(pull)) if pull.number > previous => record_opened(journal, id, pull.number),
                _ => Err(lost.into()),
            },
        }
    }

    async fn read<T: DeserializeOwned>(&self, path: &str) -> Result<T, HostError> {
        let answer = self.call(Method::GET, path, None).await?;
        answer.json().await.map_err(unclear)
    }

    async fn pages<P: DeserializeOwned, T>(
        &self,
        path: &str,
        items: fn(P) -> Vec<T>,
    ) -> Result<Vec<T>, HostError> {
        let mut all = Vec::new();
        for page in 1.. {
            let path = format!("{path}?per_page={PAGE}&page={page}");
            let found = items(self.read(&path).await?);
            let last = found.len() < PAGE;
            all.extend(found);
            if last {
                break;
            }
        }
        Ok(all)
    }
}

fn record_opened(journal: &mut Journal, id: u64, number: u64) -> Result<u64, OfferError> {
    journal
        .end(id, Ending::Happened)
        .map_err(|source| OfferError::Opened { number, source })?;
    Ok(number)
}

fn unclear(error: reqwest::Error) -> HostError {
    HostError::Unclear(error.without_url().to_string())
}

fn number(id: &str) -> Result<u64, HostError> {
    id.parse()
        .map_err(|_| HostError::Refused("a pull request is named by its number".into()))
}

/// GitHub counts a skipped or neutral check as passed.
fn state(conclusion: Option<&str>) -> CheckState {
    match conclusion {
        None => CheckState::Pending,
        Some("success" | "neutral" | "skipped") => CheckState::Passed,
        Some(_) => CheckState::Failed,
    }
}

impl Host for GitHub {
    async fn proposal(&self, id: &str) -> Result<Proposal, HostError> {
        let pull: Pull = self.read(&format!("pulls/{}", number(id)?)).await?;
        let state = match (pull.merged, pull.merge_commit_sha) {
            (true, Some(commit)) => ProposalState::Merged(commit),
            (true, None) => {
                return Err(HostError::Unclear("the merge has no commit yet".into()));
            }
            // Before a merge that field names a trial merge.
            (false, _) if pull.state == "open" => ProposalState::Open,
            (false, _) => ProposalState::Closed,
        };
        Ok(Proposal {
            head: pull.head.sha,
            base_branch: pull.base.name,
            base: pull.base.sha,
            state,
        })
    }

    async fn checks(&self, head: &str) -> Result<Vec<CheckRun>, HostError> {
        if head.is_empty() || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(HostError::Refused("not a commit".into()));
        }
        let path = format!("commits/{head}/check-runs");
        let runs = self.pages(&path, |page: Runs| page.check_runs).await?;
        // The older interface, which some services still use.
        let path = format!("commits/{head}/statuses");
        let statuses = self.pages(&path, |page: Vec<Status>| page).await?;
        let runs = runs.into_iter().map(|run| CheckRun {
            state: state(run.conclusion.as_deref()),
            source: run.app.map_or_else(String::new, |app| app.slug),
            name: run.name,
            commit: run.head_sha,
            order: run.id,
        });
        let statuses = statuses.into_iter().map(|status| CheckRun {
            state: match status.state.as_str() {
                "success" => CheckState::Passed,
                "pending" => CheckState::Pending,
                _ => CheckState::Failed,
            },
            source: "status".into(),
            name: status.context,
            // The address asked for this commit alone.
            commit: head.into(),
            order: status.id,
        });
        Ok(runs.chain(statuses).collect())
    }

    async fn merge(&self, id: &str, head: &str) -> Result<String, HostError> {
        let path = format!("pulls/{}/merge", number(id)?);
        let body = serde_json::json!({"sha": head, "merge_method": "merge"});
        let answer = self.call(Method::PUT, &path, Some(body)).await?;
        let merged: Merged = answer.json().await.map_err(unclear)?;
        if merged.merged {
            Ok(merged.sha)
        } else {
            Err(HostError::Unclear("the merge is not confirmed".into()))
        }
    }
}
