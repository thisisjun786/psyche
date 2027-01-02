// SPDX-License-Identifier: AGPL-3.0-only
#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

// The tests in here use the helpers of those outside.
#[cfg(test)]
extern crate self as psys_session_journal;

pub mod arrival;
#[cfg(test)]
#[path = "../tests/support/cases.rs"]
mod cases;
mod codec;
mod entries;
mod erase;
mod events;
mod family;
mod file;
mod files;
pub mod journals;
mod originals;
mod past;
mod pieces;
#[cfg(test)]
#[allow(dead_code, reason = "every place for journals shares these")]
#[path = "../tests/support/store.rs"]
mod store;
pub use past::visible;
pub mod publication;
mod sessions;
mod text;
mod trace;
pub(crate) use sessions::cleared;
pub use sessions::{
    Entries, Launch, Overview, RebuildView, SessionInfo, Sessions, Shown, Trace, owner_digest,
};
pub use text::{MASKED_ARGUMENTS, mask_answer};
pub use trace::{SummaryId, SummaryNode, SummaryPage, SummaryTrace};
pub mod tools;
pub use erase::{Swept, WITHDRAWN, WithdrawalFilter, cover, quotes, sweep};
#[cfg(unix)]
pub use file::JournalBackup;
pub use file::{FileJournal, FileStore, take_file_journals};
pub use journals::{Journals, SessionStore};
pub use originals::{Leftovers, Originals, OriginalsBackup, backup_originals, restore_originals};
pub use psys_outlets::Store;
use psys_outlets::store::{Opened, StoreError, Writer};
use psys_permission::{Allowed, Gate, fingerprint};
use psys_types::{Act, At, Call, Json, Kind, RunId, SessionKey};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// Tells a [`Session`] what time to record. See [`Session::with_clock`].
pub type Clock = Arc<dyn Fn() -> At + Send + Sync>;

#[derive(Debug)]
pub struct Begun {
    allowed: Allowed,
    outlined: bool,
}

impl Begun {
    pub fn call(&self) -> &Call {
        self.allowed.call()
    }
    pub fn session(&self) -> &SessionKey {
        self.allowed.session()
    }
    pub fn run(&self) -> RunId {
        self.allowed.run()
    }
    /// Say that an outline will look at the result before the model does.
    #[must_use]
    pub fn for_outline(mut self, outlined: bool) -> Self {
        self.outlined = outlined;
        self
    }
    /// Whether a tool may return more than usual for the outline to shorten.
    pub fn outlined(&self) -> bool {
        self.outlined
    }
}

#[derive(Debug)]
pub enum Refused {
    OtherSession,
    OtherRun,
    Duplicate,
    OtherGate,
    Store(StoreError),
}

type Start = (RunId, u64, u64);

/// Host minutes east of UTC at this instant, including daylight saving.
/// Only writers and live contexts consult the machine's time zone.
pub fn utc_offset_min(at: At) -> Option<i32> {
    let instant = time::OffsetDateTime::from_unix_timestamp((at.0 / 1000) as i64).ok()?;
    let offset = time::UtcOffset::local_offset_at(instant).ok()?;
    Some(i32::from(offset.whole_minutes())).filter(|n| (-1440..=1440).contains(n))
}

/// This instant on the host's clock, as `2030-01-31 09:05 +09:00`.
/// Without a known time zone it is UTC.
pub fn local_time(at: At) -> Option<String> {
    let instant = time::OffsetDateTime::from_unix_timestamp((at.0 / 1000) as i64).ok()?;
    let offset = time::UtcOffset::local_offset_at(instant).unwrap_or(time::UtcOffset::UTC);
    let local = instant.checked_to_offset(offset)?;
    let (hours, minutes, _) = offset.as_hms();
    let sign = if offset.is_negative() { '-' } else { '+' };
    Some(format!(
        "{} {:02}:{:02} {sign}{:02}:{:02}",
        local.date(),
        local.hour(),
        local.minute(),
        hours.unsigned_abs(),
        minutes.unsigned_abs()
    ))
}

pub struct Session<S> {
    writer: Writer,
    run: RunId,
    // Only reads from earlier openings retain a retry fingerprint.
    begun: HashMap<Start, Option<[u8; 32]>>,
    lines: Vec<Json>,
    erased: WithdrawalFilter,
    parent_filter: Option<WithdrawalFilter>,
    checked: entries::State,
    items: Vec<psys_types::Item>,
    origins: Vec<(u64, String)>,
    request_through: Option<u64>,
    /// The last item when a withdrawal last changed recorded text here.
    swept: u64,
    /// `None` is the system clock.
    clock: Option<Clock>,
    offset_at: Arc<dyn Fn(At) -> Option<i32> + Send + Sync>,
    arrival: psys_outlets::store::Arrival,
    torn: bool,
    doubtful_tail: Option<u64>,
    failed: Option<StoreError>,
    gate: Gate,
    store: S,
}

/// The name of a session in every journal line, for a store to compare.
#[must_use]
pub fn identity(key: &SessionKey) -> Value {
    json!({
        "product": key.owner.product(),
        "person": key.owner.person(),
        "agent": key.owner.agent(),
        "name": key.name,
    })
}

fn recorded_call(allowed: &Allowed) -> Value {
    let call = allowed.call();
    let kind = match call.act.kind {
        Kind::Outward => "outward",
        Kind::Read => "read",
        Kind::Child => "child",
    };
    json!({
        "run": allowed.run().0,
        "id": call.act.id,
        "rev": call.act.rev,
        "kind": kind,
        "tool": call.tool,
        "args": call.args,
        "print": fingerprint(allowed.run(), call),
    })
}

impl<S: Store> Session<S> {
    /// Bind the next withdrawal receipt to the history actually sent. Another
    /// withdrawal may be appended before the provider answers.
    pub fn mark_request(&mut self) {
        self.request_through = self.items.last().map(|item| item.seq);
    }

    /// Older receipts have no explicit boundary.
    pub fn request_through(&self, receipt: &psys_types::Item) -> u64 {
        self.lines
            .get(receipt.seq as usize - 1)
            .and_then(|line| serde_json::from_str::<Value>(&line.0).ok())
            .and_then(|line| line["request_through"].as_u64())
            .unwrap_or(receipt.seq - 1)
    }

    /// Whether the entry at `seq` was copied from another conversation.
    pub fn inherited(&self, seq: u64) -> bool {
        self.origins.iter().any(|(end, _)| seq <= *end)
    }

    /// The same source as Past, including lines inherited through nested forks.
    pub fn line_source(&self, item: &psys_types::Item, part: usize) -> psys_types::SourceRef {
        past::source_of(self.key(), &self.origins, item.seq, part, item.revision)
    }

    pub async fn open(
        key: SessionKey,
        run: RunId,
        gate: &Gate,
        store: S,
    ) -> Result<Self, StoreError> {
        let Opened {
            writer,
            lines,
            torn,
        } = store.open(key.clone()).await?;
        if writer.key() != &key {
            return Err(StoreError::Taken);
        }
        let Validated {
            begun,
            checked,
            items,
            origins,
            settled_tail,
            ..
        } = validate(&key, &lines)?;
        Ok(Self {
            doubtful_tail: writer.doubtful_tail().filter(|n| Some(*n) != settled_tail),
            writer,
            run,
            begun,
            erased: WithdrawalFilter::read(&lines)?,
            parent_filter: None,
            lines,
            checked,
            items,
            origins,
            request_through: None,
            swept: 0,
            clock: None,
            offset_at: Arc::new(utc_offset_min),
            arrival: Default::default(),
            torn,
            failed: None,
            gate: gate.clone(),
            store,
        })
    }

    /// Move this validated session to another run without reopening the store.
    pub fn enter_run(
        &mut self,
        key: &SessionKey,
        run: RunId,
        gate: &Gate,
    ) -> Result<(), StoreError> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        if self.writer.key() != key || self.gate.id() != gate.id() {
            return Err(StoreError::Taken);
        }
        self.run = run;
        self.request_through = None;
        Ok(())
    }
}

struct Validated {
    // Only the host can opt an arrival into World. A mixed run stays private.
    world_runs: HashMap<RunId, bool>,
    summary_omissions: HashMap<u64, [u8; 32]>,
    offsets: Vec<Option<i32>>,
    launches: Vec<Launch>,
    settled_tail: Option<u64>,
    begun: HashMap<Start, Option<[u8; 32]>>,
    checked: entries::State,
    items: Vec<psys_types::Item>,
    // Inclusive ends of copied segments, with the original session name.
    origins: Vec<(u64, String)>,
}
fn validate(key: &SessionKey, lines: &[Json]) -> Result<Validated, StoreError> {
    let mut world_runs = HashMap::new();
    let mut summary_omissions = HashMap::new();
    let mut offsets = Vec::with_capacity(lines.len());
    let mut begun = HashMap::new();
    let mut checked = entries::State::default();
    let mut items = Vec::new();
    let mut origins = Vec::new();
    let mut settled_tail = None;
    let mut launches = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let damaged = || StoreError::Damaged {
            seq: index as u64 + 1,
        };
        let entry: Value = serde_json::from_str(&line.0).map_err(|_| damaged())?;
        let offset = entry
            .get("utc_offset_min")
            .map(|v| {
                v.as_i64()
                    .filter(|n| (-1440..=1440).contains(n))
                    .map(|n| n as i32)
                    .ok_or_else(damaged)
            })
            .transpose()?;
        // Preserve raw sequence positions, including gaps between typed items.
        offsets.push(offset);
        if index == 0
            && let Some(raw) = entry.get("origins")
        {
            origins =
                serde_json::from_value::<Vec<(u64, String)>>(raw.clone()).map_err(|_| damaged())?;
            let mut previous = 0;
            for (end, _) in &origins {
                if *end <= previous || *end > lines.len() as u64 {
                    return Err(damaged());
                }
                previous = *end;
            }
        }
        if let Some(raw) = entry.get("item") {
            let mut item = codec::decode(raw).map_err(|error| match error {
                StoreError::Damaged { .. } => damaged(),
                other => other,
            })?;
            if item.seq != index as u64 + 1 {
                return Err(damaged());
            }
            if let Some(raw) = entry.get("summary_omissions") {
                if !matches!(item.event, psys_types::Entry::Shortened(_)) {
                    return Err(damaged());
                }
                summary_omissions.insert(
                    item.seq,
                    serde_json::from_value(raw.clone()).map_err(|_| damaged())?,
                );
            }
            checked.restore_owner(&mut item);
            if checked.check(key, &item, &items, &[], entry["recovery_pending"] == true) {
                if matches!(item.event, psys_types::Entry::Words(_)) {
                    let arrival = arrival::decode(&entry).map_err(|_| damaged())?;
                    *world_runs.entry(item.run).or_insert(true) &= arrival.world_exchange;
                }
                items.push(item);
            } else if items.is_empty() || !checked.invalid_child_transition(&item) {
                return Err(damaged());
            }
            // Legacy orphan starts and premature ends keep their raw sequence
            // but cannot create a phantom child or prevent run recovery.
        } else if let Some(raw) = entry.get("settled_tail") {
            let number = raw.as_u64().ok_or_else(damaged)?;
            if entry != json!({"settled_tail":number}) {
                return Err(damaged());
            }
            settled_tail = Some(number);
        } else if let Some(raw) = entry.get("launched") {
            launches.push(Launch {
                seq: index as u64 + 1,
                at: entry
                    .get("at")
                    .map(|v| v.as_u64().map(psys_types::At).ok_or_else(damaged))
                    .transpose()?,
                receipt: serde_json::from_value(raw.clone()).map_err(|_| damaged())?,
            });
        } else if !["allowed", "note"].iter().any(|k| entry.get(k).is_some()) {
            return Err(damaged());
        }
        let Some(batch) = entry.get("allowed") else {
            continue;
        };
        if entry["session"] != identity(key) {
            return Err(damaged());
        }
        let mut seen = HashSet::new();
        for act in batch.as_array().ok_or_else(damaged)? {
            let run = RunId(act["run"].as_u64().ok_or_else(damaged)?);
            let id = act["id"].as_u64().ok_or_else(damaged)?;
            let rev = act["rev"].as_u64().ok_or_else(damaged)?;
            let start = (run, id, rev);
            if !seen.insert(start) {
                return Err(damaged());
            }
            let print = if act["kind"] == "read" {
                let call = Call {
                    act: Act {
                        id,
                        rev,
                        kind: Kind::Read,
                    },
                    tool: act["tool"].as_str().ok_or_else(damaged)?.into(),
                    args: act["args"].as_str().ok_or_else(damaged)?.into(),
                };
                let print = fingerprint(run, &call);
                if act["print"] != json!(print) {
                    return Err(damaged());
                }
                Some(print)
            } else {
                None
            };
            if let Some(previous) = begun.insert(start, print)
                && (print.is_none() || previous != print || checked.completed(run, id))
            {
                return Err(damaged());
            }
        }
    }
    Ok(Validated {
        world_runs,
        summary_omissions,
        offsets,
        launches,
        settled_tail,
        begun,
        checked,
        items,
        origins,
    })
}

impl<S: Store> Session<S> {
    pub fn key(&self) -> &SessionKey {
        self.writer.key()
    }
    /// Where the originals of attached files are. `None` if this store keeps
    /// no such place.
    #[must_use]
    pub fn files(&self) -> Option<std::sync::Arc<dyn psys_outlets::store::Files>> {
        self.writer.files().cloned()
    }
    pub fn run(&self) -> RunId {
        self.run
    }
    /// Override the host offset lookup for future writes only.
    pub fn with_offset_lookup(
        mut self,
        lookup: impl Fn(At) -> Option<i32> + Send + Sync + 'static,
    ) -> Self {
        self.offset_at = Arc::new(lookup);
        self
    }
    /// Record future lines at the time this clock gives, such as the date in a
    /// simulation or a replay. Without one it is the system clock. Only recorded
    /// times follow it. Timeouts, locks and retries still wait in real time.
    #[must_use]
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = Some(clock);
        self
    }
    /// The time that a line recorded now would get.
    ///
    /// # Errors
    /// Fails if the system clock is set before 1970.
    pub fn now(&self) -> Result<At, StoreError> {
        self.clock
            .as_ref()
            .map_or_else(entries::now, |clock| Ok(clock()))
    }
    pub fn torn(&self) -> bool {
        self.torn
    }
    /// Number of the latest potentially confirmed batch still awaiting recovery.
    pub fn doubtful_tail(&self) -> Option<u64> {
        self.doubtful_tail
    }
    pub fn read(&self) -> &[Json] {
        &self.lines
    }

    async fn append(&mut self, entry: Value) -> Result<(), StoreError> {
        text::check(&entry, self.lines.len() as u64 + 1)?;
        self.append_batch(vec![Json(entry.to_string())]).await
    }

    async fn append_batch(&mut self, lines: Vec<Json>) -> Result<(), StoreError> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        let after = self.lines.len() as u64;
        // Cancellation during the await also requires reopening before continuing.
        self.failed = Some(StoreError::Unsure("append interrupted".into()));
        match self.store.append(&mut self.writer, after, &lines).await {
            Ok(seq) if seq == after + lines.len() as u64 => {
                self.lines.extend(lines);
                self.failed = None;
                Ok(())
            }
            result => {
                let error = result
                    .err()
                    .unwrap_or_else(|| StoreError::Unsure("unexpected sequence".into()));
                self.failed = Some(error.clone());
                Err(error)
            }
        }
    }

    pub async fn note(&mut self, line: &str) -> Result<(), StoreError> {
        let mut note = line.to_owned();
        for filter in self.filters() {
            filter.raw_note(&mut note);
        }
        self.append(json!({"session": identity(self.key()), "run": self.run.0, "note": note}))
            .await
    }

    /// Validate the entire batch before writing a single durable record.
    pub async fn begin(&mut self, all: Vec<Allowed>) -> Result<Vec<Begun>, Refused> {
        if all.iter().any(|a| a.gate() != self.gate.id()) {
            return Err(Refused::OtherGate);
        }
        if all.iter().any(|a| a.session() != self.key()) {
            return Err(Refused::OtherSession);
        }
        if all.iter().any(|a| a.run() != self.run) {
            return Err(Refused::OtherRun);
        }
        let mut batch = HashSet::with_capacity(all.len());
        for allowed in &all {
            if allowed.call().args == MASKED_ARGUMENTS
                || self
                    .filters()
                    .any(|filter| filter.copied_json(&allowed.call().args))
            {
                return Err(Refused::Duplicate);
            }
            let act = allowed.call().act;
            if act.kind == Kind::Outward && self.doubtful_tail.is_some() {
                return Err(Refused::Store(StoreError::Unsure(
                    "unsettled journal tail".into(),
                )));
            }
            let key = (allowed.run(), act.id, act.rev);
            if !batch.insert(key) {
                return Err(Refused::Duplicate);
            }
            // A damaged tail can lose the start but keep the later result.
            if self.checked.completed(allowed.run(), act.id)
                || self.begun.get(&key).is_some_and(|previous| {
                    act.kind != Kind::Read
                        || *previous != Some(fingerprint(allowed.run(), allowed.call()))
                })
            {
                return Err(Refused::Duplicate);
            }
        }
        let Some(first) = all.first() else {
            return Ok(Vec::new());
        };
        let entry = json!({
            "session": identity(first.session()),
            "allowed": all.iter().map(recorded_call).collect::<Vec<_>>(),
        });
        self.append(entry).await.map_err(Refused::Store)?;
        self.begun.extend(batch.into_iter().map(|key| (key, None)));
        Ok(all
            .into_iter()
            .map(|allowed| Begun {
                allowed,
                outlined: false,
            })
            .collect())
    }
}
