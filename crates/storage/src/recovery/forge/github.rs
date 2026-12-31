// SPDX-License-Identifier: AGPL-3.0-only
//! Pull requests, checks and merges on GitHub or a GitHub Enterprise server.
use super::landing::{CheckRun, CheckState, Host, HostError, Proposal, ProposalState};
use reqwest::{Client, Method, StatusCode, Url};
use serde::{Deserialize, de::DeserializeOwned};
use std::time::Duration;

const PAGE: usize = 100;

/// One repository. The ID of a proposal is the number of a pull request.
pub struct GitHub {
    client: Client,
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
            super::name(part).map_err(|_| invalid())?;
        }
        let base = format!("{}/repos/{owner}/{repository}/", api.trim_end_matches('/'));
        let client = crate::http_client::builder()
            .timeout(Duration::from_secs(60))
            // A redirect could carry the token elsewhere.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("psyche")
            .build()
            .map_err(|_| invalid())?;
        Ok(Self {
            client,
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
