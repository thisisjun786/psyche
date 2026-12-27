// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One immutable chain per owner and work ID, shared by ordered and concurrent work.
use super::{Edition, Output, Report, Result, orchestration::Plan};
use crate::live::Wall;
use psyche_model::Clock;
use psyche_outlets::commit::{Claimed, Commit, Committed, Proposal, Step, StepKey};
use psyche_types::{Json, Owner, SourceRef};
use serde::Serialize;
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const ENGINE: &str = "completion";

pub(super) struct Ledger<'a> {
    seat: &'a dyn Commit,
    pub owner: Owner,
    pub id: String,
    pub directory: PathBuf,
}

#[derive(Default)]
pub(super) struct Log {
    seq: Option<u64>,
    retry: String,
    pub edition: Option<Edition>,
    pub history: Vec<Report>,
    pub plan: Option<Plan>,
    pub outputs: std::collections::BTreeMap<String, Output>,
}

impl Log {
    pub(super) fn next(&self) -> (&'static str, u64) {
        if self.plan.is_some() {
            return ("artifact", self.seq.expect("recorded plan"));
        }
        let revision = self.history.len() as u64 + 1;
        if self
            .edition
            .as_ref()
            .is_some_and(|e| e.revision == revision)
        {
            ("completed", revision)
        } else {
            ("edition", revision)
        }
    }
}

impl<'a> Ledger<'a> {
    pub async fn start(
        seat: &'a dyn Commit,
        owner: Owner,
        id: &str,
        directory: &Path,
    ) -> Result<Self> {
        if id.trim().is_empty() || id.contains('/') || id.chars().any(char::is_control) {
            return Err("invalid work ID");
        }
        let directory = directory
            .canonicalize()
            .map_err(|_| "cannot resolve output directory")?;
        if !directory.is_dir() {
            return Err("invalid output directory");
        }
        seat.start(ENGINE)
            .await
            .map_err(|_| "cannot start completion records")?;
        Ok(Self {
            seat,
            owner,
            id: id.into(),
            directory,
        })
    }

    pub fn location(&self) -> Result<[u64; 2]> {
        let metadata = self
            .directory
            .symlink_metadata()
            .map_err(|_| "cannot inspect output directory")?;
        if !metadata.is_dir() {
            return Err("invalid output directory");
        }
        Ok([metadata.dev(), metadata.ino()])
    }

    pub async fn current(&self, revision: u64) -> Result<Log> {
        let log = self.read().await?;
        if log.edition.as_ref().map(|e| e.revision) != Some(revision) {
            return Err("work has changed; reopen it");
        }
        Ok(log)
    }

    pub async fn read(&self) -> Result<Log> {
        let prefix = format!("{}/", self.id);
        let mut after = 0;
        let mut log = Log::default();
        loop {
            let records = self
                .seat
                .read(ENGINE, &self.owner, after, 128)
                .await
                .map_err(|_| "cannot read completion records")?;
            if records.is_empty() {
                break;
            }
            for record in records {
                after = record.seq;
                let Some(key) = record.key.0.strip_prefix(&prefix) else {
                    continue;
                };
                let (kind, revision) = log.next();
                if key != format!("{kind}/{revision}{}", log.retry) {
                    return Err("invalid completion sequence");
                }
                log.seq = Some(record.seq);
                log.retry.clear();
                let body = &record.proposal.body.0;
                match record.proposal.kind.as_str() {
                    "give_up" => log.retry = format!("/after/{}", record.seq),
                    "plan" if (kind, revision) == ("edition", 1) => {
                        log.plan = Some(serde_json::from_str(body).map_err(|_| "invalid plan")?);
                    }
                    "artifact" if kind == "artifact" => {
                        let file: Output =
                            serde_json::from_str(body).map_err(|_| "invalid artifact")?;
                        log.outputs.insert(file.step.id.clone(), file);
                    }
                    "edition" if kind == "edition" => {
                        let next: Edition =
                            serde_json::from_str(body).map_err(|_| "invalid edition")?;
                        if next.revision != revision || next.outputs.is_empty() {
                            return Err("invalid edition");
                        }
                        log.edition = Some(next);
                    }
                    "completed" if kind == "completed" => {
                        let report: Report =
                            serde_json::from_str(body).map_err(|_| "invalid report")?;
                        let current = log.edition.as_ref().ok_or("missing edition")?;
                        if !report.complete()
                            || report.revision != revision
                            || current.report(self, |dispatch| report.receipt(dispatch)) != report
                        {
                            return Err("invalid completion record");
                        }
                        log.history.push(report);
                    }
                    _ => return Err("invalid completion history"),
                }
            }
        }
        if let Some(edition) = &log.edition
            && edition.location != self.location()?
        {
            return Err("reopen work in its original output directory");
        }
        Ok(log)
    }

    pub async fn write<T: Serialize>(
        &self,
        kind: &str,
        revision: u64,
        log: &mut Log,
        prepare: impl FnOnce(u64, &Log) -> Result<T>,
    ) -> Result<T> {
        // Each predecessor has just one possible successor key. Other work
        // under this owner can advance independently of this chain.
        // A plan reserves the same first key as an ordered edition. The
        // same work ID can never acquire two meanings, even in a race.
        let key_kind = if kind == "plan" { "edition" } else { kind };
        if (key_kind, revision) != log.next() {
            return Err("work already recorded");
        }
        let step = Step {
            engine: ENGINE.into(),
            owner: self.owner.clone(),
            key: StepKey(format!("{}/{key_kind}/{revision}{}", self.id, log.retry)),
            basis: log
                .seq
                .map(|seq| SourceRef {
                    id: format!("record:{seq}"),
                    revision: 1,
                })
                .into_iter()
                .collect(),
            seen: None,
        };
        let claim = match self
            .seat
            .claim(step, Wall.now(), 30_000, 3)
            .await
            .map_err(|_| "cannot claim work")?
        {
            Claimed::Yours(claim) => claim,
            Claimed::GiveUp(claim) => {
                // Close the failed step. Only a new host request can use
                // the successor key scoped to this interruption record.
                let stopped = Proposal {
                    kind: "give_up".into(),
                    at: Wall.now(),
                    body: Json("{}".into()),
                    made_from: claim.step().basis.clone(),
                };
                return match self.seat.commit(claim, vec![stopped]).await {
                    Ok(Committed::Written(_)) => {
                        Err("work interrupted repeatedly; retry explicitly")
                    }
                    _ => Err("cannot confirm interruption; reopen work to check"),
                };
            }
            Claimed::Already => return Err("work already recorded"),
            Claimed::Held(_) => return Err("work in progress"),
            Claimed::No(_) => return Err("work refused"),
        };
        let prepared = prepare(claim.fence(), log).and_then(|value| {
            let body = serde_json::to_string(&value).map_err(|_| "cannot encode work")?;
            Ok((value, Json(body)))
        });
        let (value, body) = match prepared {
            Ok(pair) => pair,
            Err(error) => {
                let _ = self.seat.release(claim).await;
                return Err(error);
            }
        };
        let proposal = Proposal {
            kind: kind.into(),
            at: Wall.now(),
            body,
            made_from: claim.step().basis.clone(),
        };
        match self.seat.commit(claim, vec![proposal]).await {
            Ok(Committed::Written(records)) if records.len() == 1 => {
                log.seq = Some(records[0]);
                log.retry.clear();
                Ok(value)
            }
            Ok(Committed::Already(_)) => Err("work already recorded; reopen it"),
            Ok(Committed::Refused(_)) => Err("work refused"),
            Ok(Committed::Written(_)) | Err(_) => Err("commit uncertain; reopen work to check"),
        }
    }
}

pub(super) mod owner {
    use psyche_types::Owner;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(owner: &Owner, serializer: S) -> Result<S::Ok, S::Error> {
        [owner.product(), owner.person(), owner.agent()].serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Owner, D::Error> {
        let [product, person, agent] = <[String; 3]>::deserialize(deserializer)?;
        Owner::new(&product, &person, &agent)
            .ok_or_else(|| serde::de::Error::custom("invalid owner"))
    }
}
