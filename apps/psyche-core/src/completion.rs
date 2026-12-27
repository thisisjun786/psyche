// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! File and delivery evidence for host-authorized recipes and concurrent work.
//! The host owns the output directory and receipt lookup. Neither a model
//! response nor the contents of an output file can supply a receipt.
pub mod advice;
mod ledger;
mod orchestration;

pub use orchestration::{Goal, Outcome, Progress, Status, Task};

use ledger::Ledger;
use psyche_outlets::commit::Commit;
use psyche_types::Owner;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Part {
    Text(String),
    Use(String),
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub id: String,
    /// Results that must actually be consumed for the work to be complete.
    pub requires: Vec<String>,
    pub parts: Vec<Part>,
    pub send_to: Option<String>,
}

impl Step {
    pub fn value(id: &str, text: &str) -> Self {
        Self {
            id: id.into(),
            requires: Vec::new(),
            parts: vec![Part::Text(text.into())],
            send_to: None,
        }
    }

    fn compose<'a>(
        &self,
        ledger: &Ledger<'_>,
        input: impl Fn(&str) -> Result<&'a Output>,
    ) -> Result<(Vec<u8>, BTreeMap<String, u64>)> {
        let mut bytes = Vec::new();
        let mut used = BTreeMap::new();
        for part in &self.parts {
            match part {
                Part::Text(text) => bytes.extend_from_slice(text.as_bytes()),
                Part::Use(id) => {
                    let input = input(id)?;
                    bytes.extend(input.read(ledger)?);
                    used.insert(id.clone(), input.revision);
                }
            }
        }
        Ok((bytes, used))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Dispatch {
    #[serde(with = "ledger::owner")]
    pub owner: Owner,
    pub work: String,
    pub step: String,
    /// The file's own revision, retained across unrelated corrections.
    pub revision: u64,
    pub digest: String,
    pub destination: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Receipt {
    pub dispatch: Dispatch,
    pub confirmation: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub revision: u64,
    pub reason: Option<String>,
    pub unused: Vec<(String, String)>,
    pub pending: Vec<Dispatch>,
    pub receipts: Vec<Receipt>,
}

impl Report {
    pub fn complete(&self) -> bool {
        self.pending.is_empty() && self.unused.is_empty()
    }

    fn receipt(&self, dispatch: &Dispatch) -> Option<Receipt> {
        self.receipts
            .iter()
            .find(|r| &r.dispatch == dispatch)
            .cloned()
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Output {
    step: Step,
    revision: u64,
    fence: u64,
    digest: String,
    // Captured only when appending bytes from a checked file.
    used: BTreeMap<String, u64>,
}

#[derive(Serialize, Deserialize)]
struct Edition {
    location: [u64; 2],
    revision: u64,
    reason: Option<String>,
    outputs: Vec<Output>,
}

impl Edition {
    fn output(&self, id: &str) -> Result<&Output> {
        self.outputs
            .iter()
            .find(|o| o.step.id == id)
            .ok_or("unknown or out-of-order step")
    }

    fn report(
        &self,
        ledger: &Ledger<'_>,
        mut lookup: impl FnMut(&Dispatch) -> Option<Receipt>,
    ) -> Report {
        let mut report = Report {
            revision: self.revision,
            reason: self.reason.clone(),
            unused: Vec::new(),
            pending: Vec::new(),
            receipts: Vec::new(),
        };
        for output in &self.outputs {
            let step = &output.step;
            for id in &step.requires {
                if !output.used.contains_key(id) {
                    report.unused.push((step.id.clone(), id.clone()));
                }
            }
            let Some(dispatch) = output.dispatch(ledger) else {
                continue;
            };
            match lookup(&dispatch) {
                Some(r) if r.confirms(&dispatch) => report.receipts.push(r),
                _ => report.pending.push(dispatch),
            }
        }
        report
    }

    fn finish(self, ledger: &Ledger<'_>) -> Result<Self> {
        if self.location != ledger.location()? {
            return Err("output directory changed");
        }
        File::open(&ledger.directory)
            .and_then(|dir| dir.sync_all())
            .map_err(|_| "cannot save output directory")?;
        // Issuing a correction needs only its new files and the inputs
        // render actually read. Final completion checks every file again.
        for output in self.outputs.iter().filter(|o| o.revision == self.revision) {
            output.read(ledger)?;
        }
        Ok(self)
    }

    fn verify(&self, ledger: &Ledger<'_>) -> Result<()> {
        if self.location != ledger.location()? {
            return Err("output directory changed");
        }
        for output in &self.outputs {
            for (id, revision) in &output.used {
                if self.output(id)?.revision != *revision {
                    return Err("output used a different input revision");
                }
            }
            output.read(ledger)?;
        }
        Ok(())
    }

    fn render(&mut self, ledger: &Ledger<'_>, step: Step, fence: u64) -> Result<()> {
        let (bytes, used) = step.compose(ledger, |id| self.output(id))?;
        let output = Output {
            step,
            revision: self.revision,
            fence,
            digest: digest(&bytes),
            used,
        };
        output.write(ledger, &bytes)?;
        self.outputs.push(output);
        Ok(())
    }
}

fn digest(bytes: &[u8]) -> String {
    base16ct::lower::encode_string(&Sha256::digest(bytes))
}

impl Receipt {
    fn confirms(&self, dispatch: &Dispatch) -> bool {
        self.dispatch == *dispatch && !self.confirmation.trim().is_empty()
    }
}

impl Output {
    fn dispatch(&self, ledger: &Ledger<'_>) -> Option<Dispatch> {
        Some(Dispatch {
            owner: ledger.owner.clone(),
            work: ledger.id.clone(),
            step: self.step.id.clone(),
            revision: self.revision,
            digest: self.digest.clone(),
            destination: self.step.send_to.clone()?,
        })
    }

    fn write(&self, ledger: &Ledger<'_>, bytes: &[u8]) -> Result<()> {
        let mut file = File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(self.path(ledger))
            .map_err(|_| "cannot create output")?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| "cannot save output")
    }

    fn path(&self, ledger: &Ledger<'_>) -> PathBuf {
        // The seat fence keeps a crashed or superseded writer's files separate.
        let owner = &ledger.owner;
        let identity = [
            owner.product(),
            owner.person(),
            owner.agent(),
            &ledger.id,
            &self.step.id,
        ];
        let name = digest(serde_json::json!(identity).to_string().as_bytes());
        ledger
            .directory
            .join(format!("{name}.{}.{}.txt", self.revision, self.fence))
    }

    fn read(&self, ledger: &Ledger<'_>) -> Result<Vec<u8>> {
        let path = self.path(ledger);
        if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return Err("missing or invalid output file");
        }
        let bytes = fs::read(path).map_err(|_| "cannot read output")?;
        if digest(&bytes) != self.digest {
            return Err("output does not match its recorded version");
        }
        Ok(bytes)
    }
}

/// A trusted host chooses the owner and commit seat once, before running any recipe.
pub struct Records {
    seat: Arc<dyn Commit>,
    owner: Owner,
}

impl Records {
    pub fn new(seat: Arc<dyn Commit>, owner: Owner) -> Self {
        Self { seat, owner }
    }

    /// Write a checked edition in a host-authorized directory. A work ID is
    /// unique within this owner's store. Reopen it after an uncertain commit.
    pub async fn create(&self, id: &str, directory: &Path, steps: Vec<Step>) -> Result<Work<'_>> {
        let mut seen = std::collections::BTreeSet::new();
        for step in &steps {
            if step.id.trim().is_empty()
                || step.parts.is_empty()
                || step.send_to.as_ref().is_some_and(|d| d.trim().is_empty())
                || step.requires.iter().any(|id| !seen.contains(id))
                || step
                    .parts
                    .iter()
                    .any(|p| matches!(p, Part::Use(id) if !seen.contains(id)))
                || !seen.insert(step.id.clone())
            {
                return Err("invalid or out-of-order recipe");
            }
        }
        if steps.is_empty() {
            return Err("empty recipe");
        }
        let ledger = Ledger::start(self.seat.as_ref(), self.owner.clone(), id, directory).await?;
        let mut log = ledger.read().await?;
        let edition = ledger
            .write("edition", 1, &mut log, |fence, _| {
                let mut edition = Edition {
                    location: ledger.location()?,
                    revision: 1,
                    reason: None,
                    outputs: Vec::new(),
                };
                for step in steps {
                    edition.render(&ledger, step, fence)?;
                }
                edition.finish(&ledger)
            })
            .await?;
        Ok(Work { ledger, edition })
    }

    pub async fn open(&self, id: &str, directory: &Path) -> Result<Work<'_>> {
        let ledger = Ledger::start(self.seat.as_ref(), self.owner.clone(), id, directory).await?;
        let edition = ledger.read().await?.edition.ok_or("work not found")?;
        Ok(Work { ledger, edition })
    }
}

pub struct Work<'a> {
    ledger: Ledger<'a>,
    edition: Edition,
}

impl Work<'_> {
    pub fn path(&self, id: &str) -> Result<PathBuf> {
        Ok(self.edition.output(id)?.path(&self.ledger))
    }

    pub async fn history(&self) -> Result<Vec<Report>> {
        Ok(self.ledger.read().await?.history)
    }

    /// Query trusted delivery records only. This operation never sends or retries.
    pub async fn check(
        &mut self,
        mut lookup: impl FnMut(&Dispatch) -> Option<Receipt>,
    ) -> Result<Report> {
        let mut log = self.ledger.current(self.edition.revision).await?;
        self.edition.verify(&self.ledger)?;
        let last = log.history.last();
        if let Some(done) = last.filter(|r| r.revision == self.edition.revision) {
            return Ok(done.clone());
        }
        let report = self.edition.report(&self.ledger, |dispatch| {
            last.and_then(|r| r.receipt(dispatch))
                .or_else(|| lookup(dispatch))
        });
        if !report.complete() {
            self.edition.verify(&self.ledger)?;
            return Ok(report);
        }
        self.ledger
            .write("completed", report.revision, &mut log, |_, _| {
                // Lookup may have taken time or changed the directory.
                self.edition.verify(&self.ledger)?;
                Ok(report)
            })
            .await
    }

    /// Replace one literal value after completion, then follow recorded reads in order.
    pub async fn correct(&mut self, id: &str, value: &str, reason: &str) -> Result<Vec<String>> {
        let mut log = self.ledger.current(self.edition.revision).await?;
        if log.history.last().map(|r| r.revision) != Some(self.edition.revision) {
            return Err("only completed work can be corrected");
        }
        let target = &self.edition.output(id)?.step;
        if reason.trim().is_empty()
            || !matches!(target.parts.as_slice(), [Part::Text(old)] if old != value)
        {
            return Err("correction requires a changed literal and a reason");
        }
        let revision = self
            .edition
            .revision
            .checked_add(1)
            .ok_or("revision exhausted")?;
        let mut changed = Vec::new();
        let edition = self
            .ledger
            .write("edition", revision, &mut log, |fence, _| {
                let mut next = Edition {
                    location: self.edition.location,
                    revision,
                    reason: Some(reason.into()),
                    outputs: Vec::new(),
                };
                for output in &self.edition.outputs {
                    if output.step.id != id
                        && !output.used.keys().any(|input| changed.contains(input))
                    {
                        next.outputs.push(output.clone());
                        continue;
                    }
                    let mut step = output.step.clone();
                    if step.id == id {
                        step.parts = vec![Part::Text(value.into())];
                    }
                    changed.push(step.id.clone());
                    next.render(&self.ledger, step, fence)?;
                }
                next.finish(&self.ledger)
            })
            .await?;
        self.edition = edition;
        Ok(changed)
    }
}
