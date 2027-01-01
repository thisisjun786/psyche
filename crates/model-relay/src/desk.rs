// SPDX-License-Identifier: AGPL-3.0-only
//! Admission and the life of one attempt.
//!
//! The hub sends an attempt once. It never retries, and it moves to another
//! account only where [`Gateway`] does so itself: at a limit or a failed
//! sign-in, before any part of an answer.
use crate::{
    grant::{Grant, Grants, TokenId, label, now_ms},
    ledger::{Key, Ledger},
};
use psys_model::{
    Gateway,
    relay::{
        Attempt, ErrorData, Event, Lent, PieceData, Reader, Record, Refusal, Refused, Route, State,
        ThinkingData, UsageData,
    },
};
use psys_outlets::{budget::Charge, media, model::Model};
use psys_types::{Cancel, FileRef, ModelError, Piece, Wire};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    io,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use tokio::sync::{Notify, mpsc};

/// Output tokens to reserve under a token cap for a request that names no limit.
const OUTPUT: u64 = 32_768;
/// Tokens to reserve for one picture. Providers scale larger ones down.
const PICTURE: u64 = 5_000;
/// Conversations whose account is remembered. A worker names its last account
/// again, so a forgotten one loses nothing but a waiting client.
const CONVERSATIONS: usize = 512;
/// How long a stopped request may take to close its connection or client.
const GRACE: Duration = Duration::from_secs(2);
/// How long a worker may leave its stream unread.
const STALLED: Duration = Duration::from_secs(60);
const EVENTS: usize = 64;

/// A connection that the owner lets workers use.
pub struct Upstream {
    name: String,
    gateway: Gateway,
    /// `None` for an API key, whose account is the route itself.
    shared: Option<Vec<String>>,
}

impl Upstream {
    /// A metered API key. `account` is its public label and names the route.
    #[must_use]
    pub fn api(account: &str, gateway: Gateway) -> Self {
        Self {
            name: account.to_owned(),
            gateway,
            shared: None,
        }
    }

    /// The owner's own subscription. Only the accounts in `shared` may serve a
    /// worker. Every other account of the gateway stays on this computer.
    #[must_use]
    pub fn subscription(provider: &str, gateway: Gateway, shared: &[String]) -> Self {
        Self {
            name: provider.to_owned(),
            gateway,
            shared: Some(shared.to_vec()),
        }
    }

    /// The accounts of this route that a grant names, in the gateway's order.
    fn accounts(&self, grant: &Grant) -> Vec<String> {
        let Some(shared) = &self.shared else {
            let named = grant.accounts.contains(&self.name);
            return named.then(|| self.name.clone()).into_iter().collect();
        };
        let mut accounts = self.gateway.accounts();
        accounts.retain(|account| {
            shared.contains(account) && grant.accounts.contains(&format!("{}/{account}", self.name))
        });
        accounts
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Requests that one account answers at the same time, for all workers.
    pub per_account: usize,
    /// Official clients running at the same time, waiting ones included. Short
    /// readings of an account's allowance are not counted.
    pub clients: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            per_account: 4,
            clients: 8,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Talk {
    route: usize,
    affinity: String,
    accounts: Vec<String>,
}

struct Conversation {
    lent: Arc<Lent>,
    used: Instant,
    active: usize,
}

struct Running {
    token: TokenId,
    cancel: Cancel,
}

struct Desk {
    ledger: Ledger,
    talks: HashMap<Talk, Conversation>,
    running: HashMap<Key, Running>,
    /// Requests on each API key route.
    metered: HashMap<usize, usize>,
    /// Requests that an official client is answering.
    clients: usize,
    closed: bool,
}

type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// Model calls for the workers of one hub.
pub struct Relay {
    grants: Grants,
    routes: Vec<Upstream>,
    limits: Limits,
    desk: Mutex<Desk>,
    ended: Notify,
    log: Log,
}

/// An admitted attempt. Dropping the receiver does not stop it, `cancel` does.
pub(crate) struct Admitted {
    pub events: mpsc::Receiver<Event>,
    pub cancel: Cancel,
}

fn refuse(error: Refusal) -> Refused {
    Refused {
        error,
        record: None,
    }
}

/// The parts of an encoded request that admission depends on.
#[derive(serde::Deserialize, PartialEq)]
struct Shape {
    model: String,
    #[serde(alias = "max_output_tokens")]
    max_tokens: Option<u64>,
}

impl Shape {
    fn read(text: &str) -> Result<Self, Refused> {
        serde_json::from_str(text).map_err(|_| refuse(Refusal::Invalid))
    }

    /// Two bytes of a request for each token is more than prompts need in
    /// practice. The provider's own count replaces it at the end.
    fn reserve(&self, plain: &str) -> u64 {
        let (files, encoded) = files(plain);
        let text = plain.len().saturating_sub(encoded).div_ceil(2);
        let input = u64::try_from(text).unwrap_or(u64::MAX);
        let input = input.saturating_add(files);
        input.saturating_add(self.max_tokens.unwrap_or(OUTPUT))
    }
}

/// Tokens to reserve for the files of a request, and the bytes that encode
/// them. Their size in Base64 says nothing about their tokens.
fn files(plain: &str) -> (u64, usize) {
    fn tokens(mime: &str, encoded: usize) -> u64 {
        if mime.starts_with("image/") {
            return PICTURE;
        }
        media::estimate(&FileRef {
            sha256: String::new(),
            size: encoded as u64 / 4 * 3,
            mime: mime.into(),
            name: String::new(),
        })
    }
    /// The type of a data URL that holds a file.
    fn data(text: &str) -> Option<&str> {
        let (mime, _) = text.strip_prefix("data:")?.split_once(";base64,")?;
        media::Kind::of(mime).map(|_| mime)
    }
    fn walk(value: &Value, found: &mut (u64, usize)) {
        match value {
            Value::String(text) => {
                if let Some(mime) = data(text) {
                    *found = (found.0 + tokens(mime, text.len()), found.1 + text.len());
                }
            }
            Value::Array(items) => items.iter().for_each(|item| walk(item, found)),
            Value::Object(fields) => {
                if let Some(Value::String(mime)) = fields.get("media_type")
                    && let Some(Value::String(data)) = fields.get("data")
                {
                    *found = (found.0 + tokens(mime, data.len()), found.1 + data.len());
                } else {
                    fields.values().for_each(|field| walk(field, found));
                }
            }
            _ => {}
        }
    }
    let mut found = (0, 0);
    if let Ok(request) = serde_json::from_str(plain) {
        walk(&request, &mut found);
    }
    found
}

fn affinity(grant: &Grant, conversation: &str) -> String {
    let mut hash = Sha256::new();
    for part in [&grant.worker, &grant.run, conversation] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    base16ct::lower::encode_string(&hash.finalize())
}

impl Relay {
    /// Open the hub's private folder. A second hub on it is refused.
    ///
    /// # Errors
    /// Fails if the folder is in use, or a route cannot be offered.
    pub fn open(
        state: &Path,
        routes: Vec<Upstream>,
        limits: Limits,
        log: impl Fn(&str) + Send + Sync + 'static,
    ) -> io::Result<Arc<Self>> {
        let invalid = |why| Err(io::Error::new(io::ErrorKind::InvalidInput, why));
        if limits.per_account == 0 || limits.clients == 0 {
            return invalid("the limits of a hub must be at least 1");
        }
        let mut names = HashSet::new();
        for route in &routes {
            if route.gateway.reader().is_none() {
                return invalid("a hub does not pass on another hub");
            }
            if !label(&route.name) || !names.insert(route.name.as_str()) {
                return invalid(
                    "each route needs its own name of 1 to 64 letters, digits, dots, hyphens or underscores",
                );
            }
            let own = route.gateway.accounts();
            if route.shared.iter().flatten().any(|one| !own.contains(one)) {
                return invalid("a shared subscription account is not configured");
            }
            route.gateway.limit_accounts(limits.per_account);
        }
        let grants = Grants::open(state)?;
        let desk = Desk {
            ledger: Ledger::open(state)?,
            talks: HashMap::new(),
            running: HashMap::new(),
            metered: HashMap::new(),
            clients: 0,
            closed: false,
        };
        Ok(Arc::new(Self {
            grants,
            routes,
            limits,
            desk: Mutex::new(desk),
            ended: Notify::new(),
            log: Arc::new(log),
        }))
    }

    fn desk(&self) -> MutexGuard<'_, Desk> {
        self.desk.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub const fn grants(&self) -> &Grants {
        &self.grants
    }

    /// Everything a grant may use here.
    #[must_use]
    pub fn routes(&self, grant: &Grant) -> Vec<Route> {
        let offered = self.routes.iter().filter_map(|route| {
            let accounts = route.accounts(grant);
            (!accounts.is_empty()).then_some(Route {
                name: route.name.clone(),
                format: route.gateway.format().into(),
                reader: route.gateway.reader()?,
                accounts,
                models: grant.models.clone(),
            })
        });
        offered.collect()
    }

    /// Revoke a token and stop everything it started.
    ///
    /// # Errors
    /// Fails if no single token matches, or if it cannot be stored.
    pub fn revoke(&self, prefix: &str) -> io::Result<TokenId> {
        let id = self.grants.revoke(prefix)?;
        self.stop_token(&id);
        Ok(id)
    }

    /// Stop everything that a token started. A host that keeps its own tokens
    /// calls this when one ends, and refuses it from then on.
    pub fn stop_token(&self, id: &TokenId) {
        for one in self.desk().running.values().filter(|one| one.token == *id) {
            one.cancel.cancel();
        }
    }

    /// Stop the work of tokens that another process revoked.
    pub(crate) fn sweep(&self) {
        let running: HashSet<TokenId> = {
            let desk = self.desk();
            desk.running.values().map(|one| one.token.clone()).collect()
        };
        for id in running.iter().filter(|id| !self.grants.stands(id)) {
            self.stop_token(id);
        }
    }

    /// Accept nothing more, stop everything and wait for the receipts.
    pub async fn close(&self) {
        {
            let mut desk = self.desk();
            desk.closed = true;
            for one in desk.running.values() {
                one.cancel.cancel();
            }
        }
        let idle = self.until(|desk| desk.running.is_empty().then_some(()));
        let _ = tokio::time::timeout(GRACE * 2, idle).await;
        self.desk().talks.clear();
    }

    async fn until<T>(&self, mut ready: impl FnMut(&Desk) -> Option<T>) -> T {
        loop {
            let ended = self.ended.notified();
            tokio::pin!(ended);
            // Listen before looking, so no end slips between the two.
            ended.as_mut().enable();
            if let Some(found) = ready(&self.desk()) {
                return found;
            }
            ended.await;
        }
    }

    /// One attempt of this worker's run. Another worker's stays unknown.
    pub(crate) fn record(&self, grant: &Grant, attempt: &str) -> Result<Record, Refused> {
        let key = Key::new(&grant.worker, &grant.run, attempt);
        let found = self.desk().ledger.get(&key).cloned();
        found.ok_or_else(|| refuse(Refusal::NotFound))
    }

    /// Stop an attempt and report how it ended.
    pub(crate) async fn stop(&self, grant: &Grant, attempt: &str) -> Result<Record, Refused> {
        let key = Key::new(&grant.worker, &grant.run, attempt);
        if let Some(one) = self.desk().running.get(&key) {
            one.cancel.cancel();
        }
        let ended = self.until(|desk| {
            let running = desk.running.contains_key(&key);
            (!running).then_some(())
        });
        let _ = tokio::time::timeout(GRACE * 2, ended).await;
        self.record(grant, attempt)
    }

    /// Check an attempt against its grant and send it. Only a grant with a token cap reserves.
    pub(crate) fn admit(
        self: &Arc<Self>,
        token: TokenId,
        grant: &Grant,
        ask: Attempt,
    ) -> Result<Admitted, Refused> {
        let public = |text: &str| text.len() <= 128 && !text.is_empty() && text.is_ascii();
        if !label(&ask.attempt_id) || ask.attempt_id.len() < 8 || !public(&ask.conversation) {
            return Err(refuse(Refusal::Invalid));
        }
        let found = self.routes.iter().position(|route| route.name == ask.route);
        let route = found.ok_or_else(|| refuse(Refusal::RouteNotAllowed))?;
        let upstream = &self.routes[route];
        let accounts = upstream.accounts(grant);
        if accounts.is_empty() {
            return Err(refuse(Refusal::RouteNotAllowed));
        }
        let plain = ask.plain.as_ref().unwrap_or(&ask.bytes);
        let shape = Shape::read(&ask.bytes)?;
        // An official client reads the plain form, everything else the other.
        if ask.format != upstream.gateway.format().into() || Shape::read(plain)? != shape {
            return Err(refuse(Refusal::Invalid));
        }
        if !grant.models.contains(&shape.model) {
            return Err(refuse(Refusal::ModelNotAllowed));
        }
        let reserved = grant.max_tokens.map_or(0, |_| shape.reserve(plain));
        let key = Key::new(&grant.worker, &grant.run, &ask.attempt_id);
        let talk = Talk {
            route,
            affinity: affinity(grant, &ask.conversation),
            accounts,
        };
        let client = upstream.gateway.reader() == Some(Reader::Client);
        let metered = upstream.shared.is_none();
        let record = Record {
            attempt_id: ask.attempt_id.clone(),
            worker: grant.worker.clone(),
            run: grant.run.clone(),
            route: upstream.name.clone(),
            model: shape.model.clone(),
            format: ask.format,
            account: metered.then(|| upstream.name.clone()),
            state: State::Running,
            rejected: false,
            began: false,
            sent_ms: now_ms(),
            first_piece_ms: None,
            ended_ms: None,
            usage: UsageData::default(),
            prompt_tokens: None,
            cost_usd: None,
            thinking: ThinkingData::default(),
            charged_tokens: reserved,
            error: None,
        };
        let cancel = Cancel::default();

        let mut guard = self.desk();
        let desk = &mut *guard;
        if let Some(earlier) = desk.ledger.get(&key) {
            return Err(Refused {
                error: Refusal::Duplicate,
                record: Some(Box::new(earlier.clone())),
            });
        }
        if desk.closed {
            return Err(refuse(Refusal::Unavailable));
        }
        let on_route = desk.metered.get(&route).copied().unwrap_or_default();
        if desk.ledger.running(&token) >= grant.max_concurrent
            || (metered && on_route >= self.limits.per_account)
        {
            return Err(refuse(Refusal::Busy));
        }
        if let Some(most) = grant.max_tokens
            && desk.ledger.spent(&token).saturating_add(reserved) > most
        {
            return Err(refuse(Refusal::Budget));
        }
        let ending = if client {
            desk.room(self.limits.clients, &talk)
                .ok_or_else(|| refuse(Refusal::Busy))?
        } else {
            Vec::new()
        };
        let lent = desk
            .talk(&talk, &upstream.gateway)
            .ok_or_else(|| refuse(Refusal::RouteNotAllowed))?;
        // Nothing is sent before the attempt is on disk.
        if desk.ledger.start(token.clone(), record.clone()).is_err() {
            (self.log)("the ledger cannot be written, so nothing was sent");
            return Err(refuse(Refusal::Unavailable));
        }
        let running = Running {
            token,
            cancel: cancel.clone(),
        };
        desk.running.insert(key.clone(), running);
        if let Some(one) = desk.talks.get_mut(&talk) {
            one.active += 1;
        }
        if client {
            desk.clients += 1;
        }
        if metered {
            *desk.metered.entry(route).or_default() += 1;
        }
        drop(guard);
        // From here on dropping the place settles the attempt.
        let place = Place {
            relay: self.clone(),
            key,
            talk,
            client,
            metered,
            record: Some(record),
        };
        for lent in ending {
            lent.dismiss();
        }
        if let Some(account) = &ask.previous_account
            && place.talk.accounts.contains(account)
        {
            lent.remember(&shape.model, account);
        }
        let plain = ask.plain.unwrap_or_else(|| ask.bytes.clone());
        let wire = Wire {
            bytes: ask.bytes.into_bytes(),
            plain: plain.into_bytes(),
            ends: ask.ends,
            marks: ask.marks,
            // A hub keeps one client for each conversation, so it has no choice to make.
            once: false,
        };
        let (events, receiver) = mpsc::channel(EVENTS);
        tokio::spawn(carry(place, lent, wire, cancel.clone(), events));
        Ok(Admitted {
            events: receiver,
            cancel,
        })
    }
}

impl Desk {
    /// Make room for one more official client. Returns the conversations whose
    /// waiting clients have to end first, the longest unused before others. The
    /// conversation's own waiting client answers the request or makes way for
    /// the one that does, so it takes no further place.
    fn room(&self, most: usize, talk: &Talk) -> Option<Vec<Arc<Lent>>> {
        let mut waiting: Vec<_> = self
            .talks
            .iter()
            .filter(|(known, _)| *known != talk)
            .map(|(_, one)| (one.used, one.lent.waiting(), &one.lent))
            .filter(|(_, waiting, _)| *waiting > 0)
            .collect();
        waiting.sort_by_key(|(used, ..)| *used);
        let mut total = self.clients + 1 + waiting.iter().map(|one| one.1).sum::<usize>();
        let mut ending = Vec::new();
        for (_, count, lent) in waiting {
            if total <= most {
                break;
            }
            total -= count;
            ending.push(lent.clone());
        }
        (total <= most).then_some(ending)
    }

    fn talk(&mut self, talk: &Talk, gateway: &Gateway) -> Option<Arc<Lent>> {
        let now = Instant::now();
        if let Some(known) = self.talks.get_mut(talk) {
            known.used = now;
            return Some(known.lent.clone());
        }
        if self.talks.len() >= CONVERSATIONS {
            let idle = self.talks.iter().filter(|(_, one)| one.active == 0);
            let oldest = idle.min_by_key(|(_, one)| one.used);
            if let Some(oldest) = oldest.map(|(talk, _)| talk.clone()) {
                self.talks.remove(&oldest);
            }
        }
        let lent = Arc::new(gateway.lend(talk.affinity.clone(), &talk.accounts)?);
        let one = Conversation {
            lent: lent.clone(),
            used: now,
            active: 0,
        };
        self.talks.insert(talk.clone(), one);
        Some(lent)
    }
}

/// An attempt's share of every limit. It is given back exactly once.
struct Place {
    relay: Arc<Relay>,
    key: Key,
    talk: Talk,
    client: bool,
    metered: bool,
    record: Option<Record>,
}

impl Place {
    fn settle(&mut self, record: Record) {
        self.record = None;
        let relay = &self.relay;
        let kept = {
            let mut guard = relay.desk();
            let desk = &mut *guard;
            desk.running.remove(&self.key);
            if let Some(one) = desk.talks.get_mut(&self.talk) {
                one.active -= 1;
                one.used = Instant::now();
            }
            if self.client {
                desk.clients -= 1;
            }
            if self.metered
                && let Some(count) = desk.metered.get_mut(&self.talk.route)
            {
                *count -= 1;
            }
            desk.ledger.end(record.clone())
        };
        relay.ended.notify_waiters();
        // Public labels and counts only.
        (relay.log)(&format!(
            "attempt worker={} run={} route={} account={} model={} state={:?} tokens={}",
            record.worker,
            record.run,
            record.route,
            record.account.as_deref().unwrap_or("-"),
            record.model,
            record.state,
            record.charged_tokens,
        ));
        if kept.is_err() {
            (relay.log)("the last receipt could not be written. A restart will call it unknown");
        }
    }
}

impl Drop for Place {
    /// Reached only if the task ended without a result.
    fn drop(&mut self) {
        if let Some(mut record) = self.record.take() {
            record.state = State::Unknown;
            record.ended_ms = Some(now_ms());
            self.settle(record);
        }
    }
}

/// Own one upstream request from its start to its receipt.
async fn carry(
    mut place: Place,
    lent: Arc<Lent>,
    wire: Wire,
    cancel: Cancel,
    events: mpsc::Sender<Event>,
) {
    let Some(mut record) = place.record.clone() else {
        return;
    };
    let heard = Arc::new(Mutex::new(None));
    let measured = heard.clone();
    let gateway = lent.metered(move |measurement, extra| {
        let mut heard = measured.lock().unwrap_or_else(PoisonError::into_inner);
        *heard = Some((measurement, extra));
    });
    let _ = events.send(Event::Open(record.attempt_id.clone())).await;
    // Leaving this block drops the request, whatever it was waiting for. That
    // closes its connection or ends its client, and measures what it used.
    let result = tokio::select! {
        biased;
        result = converse(&gateway, &wire, &cancel, &events) => result,
        () = async {
            cancel.cancelled().await;
            tokio::time::sleep(GRACE).await;
        } => Err(ModelError::Cancelled),
    };
    let measured = heard.lock().unwrap_or_else(PoisonError::into_inner).take();
    record.ended_ms = Some(now_ms());
    record.state = match &result {
        Ok(()) => State::Completed,
        Err(_) if cancel.is_cancelled() => State::Interrupted,
        Err(_) => State::Failed,
    };
    record.error = result.err().map(|error| ErrorData::from(&error));
    // Without a measurement the gateway refused the request itself.
    record.charged_tokens = measured.map_or(0, |(measured, extra)| {
        let cost = measured.cost_usd.as_deref();
        let charge = Charge::measured(&measured.usage, extra.prompt_tokens, cost);
        record.rejected = measured.rejected;
        record.began = measured.first_piece.is_some();
        record.first_piece_ms = measured.first_piece.map(|at| at.0);
        record.prompt_tokens = extra.prompt_tokens;
        record.thinking = extra.thinking;
        if let Some(account) = &measured.usage.account {
            record.account = Some(account.clone());
        }
        record.usage = measured.usage.into();
        record.cost_usd = measured.cost_usd;
        if measured.rejected {
            0
        } else if charge.incomplete {
            // Unknown is not zero. Under a cap the whole reservation stays.
            charge.tokens.max(record.charged_tokens)
        } else {
            charge.tokens
        }
    });
    // Give the place back first, so the worker's next request finds it free.
    place.settle(record.clone());
    if let Some(error) = record.error.clone() {
        let _ = tell(&events, Event::Error(error)).await;
    }
    let _ = tell(&events, Event::Receipt(Box::new(record))).await;
}

async fn tell(events: &mpsc::Sender<Event>, event: Event) -> Result<(), ModelError> {
    match tokio::time::timeout(STALLED, events.send(event)).await {
        Ok(Ok(())) => Ok(()),
        _ => Err(ModelError::Cancelled),
    }
}

async fn converse(
    gateway: &Gateway,
    wire: &Wire,
    cancel: &Cancel,
    events: &mpsc::Sender<Event>,
) -> Result<(), ModelError> {
    let mut answer = gateway.send(wire, cancel).await?;
    loop {
        let piece = answer
            .next()
            .await
            .unwrap_or(Err(ModelError::Later { after_ms: None }))?;
        let end = matches!(piece, Piece::End(_));
        let told = tell(events, Event::Piece(PieceData::from(piece))).await;
        if end {
            return Ok(());
        }
        // Nobody reads any more, so nothing further may be spent.
        told.inspect_err(|_| cancel.cancel())?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_document_or_recording_reserves_far_less_than_its_bytes() {
        let data = "A".repeat(4_000_000);
        let pdf = json!({"type":"base64","media_type":"application/pdf","data":data});
        for file in [
            json!({"type":"document","source":pdf}),
            json!({"type":"input_file","file_data":format!("data:application/pdf;base64,{data}")}),
            json!({"type":"input_audio","audio_url":format!("data:audio/mpeg;base64,{data}")}),
        ] {
            let request = json!({"model":"m","max_tokens":100,"messages":[file]}).to_string();
            let reserved = Shape::read(&request).unwrap().reserve(&request);
            assert!((6_000..200_000).contains(&reserved), "{reserved}");
        }
    }

    #[test]
    fn a_picture_reserves_its_tokens_and_not_its_bytes() {
        let data = "A".repeat(1_000_000);
        let url = format!("data:image/png;base64,{data}");
        let source = json!({"type":"base64","media_type":"image/png","data":data});
        for picture in [
            json!({"type":"image","source":source}),
            json!({"type":"input_image","image_url":url}),
            json!({"type":"image_url","image_url":{"url":url}}),
        ] {
            let request = json!({"model":"m","max_tokens":100,"messages":[picture]});
            let request = request.to_string();
            let reserved = Shape::read(&request).unwrap().reserve(&request);
            assert!((5_100..5_400).contains(&reserved), "{reserved}");
        }
        let request = json!({"model":"m","max_tokens":100,"messages":[data]}).to_string();
        let reserved = Shape::read(&request).unwrap().reserve(&request);
        assert!(reserved > 500_000);
    }
}
