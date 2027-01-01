// SPDX-License-Identifier: AGPL-3.0-only
//! Jobs of the hub use its model accounts and its repositories. The hub answers
//! them at the address that gives out the jobs, so a worker needs one invitation
//! for all of it.
//!
//! A job shows the pass of its run. The hub looks the run up for each call, so a
//! removed worker, a new key, a stop or the end of the run ends the pass.
use super::inputs::{self, Brought, Cache, Inputs};
use crate::{cli, git::Server, hub::Offered, program::Failure, subscription};
use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, Request, State},
    http::{StatusCode, header::AUTHORIZATION},
    response::{IntoResponse, Response},
    routing::any,
};
use psys_fleet::{
    BoxFuture, Error,
    http::Peer,
    hub::Hub,
    key::Digest,
    process::{Processes, Program},
    records::{Exit, Job},
    spool::Left,
    tunnel::Tunnel,
    worker::{Ended, Runner, Task},
};
use psys_model::relay::{HubConnection, Refusal, Refused, Route, Routes};
use psys_model_relay::{Grant, LONGEST_HOURS, Relay, TokenId, answer, bind, spent};
use psys_storage::forge::{Admit, Caller, folder, router};
use psys_types::{Format, ModelError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

/// Where a loan stands in the payload, beside the program.
const FIELD: &str = "lend";
/// Where its repository stands.
const GIT: &str = "git";
/// Receipts of the jobs' model calls. `psyche hub` has a folder of its own, so
/// both can run at once.
const FOLDER: &str = "models";
const TRIES: u32 = 3;

/// What the owner lets one job use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Loan {
    pub models: Vec<String>,
    /// Named as in `PSYCHE_HUB`, such as `research` or `claude/work`.
    pub accounts: Vec<String>,
    /// The most tokens of each run, if the owner set a cap.
    #[serde(default, with = "cap")]
    pub max_tokens: Option<u64>,
    pub max_concurrent: usize,
}

/// An earlier worker drops a loan whose `max_tokens` is missing or no number, and
/// then runs the job without models. It never reads the value, since only the hub
/// counts tokens. So no cap is written as the largest number and read back as none.
mod cap {
    use serde::{Deserialize, Deserializer, Serializer};

    const NONE: u64 = u64::MAX;

    #[expect(clippy::ref_option, reason = "serde passes the field by reference")]
    pub fn serialize<S: Serializer>(cap: &Option<u64>, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_u64(cap.unwrap_or(NONE))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Option<u64>, D::Error> {
        Ok(Option::<u64>::deserialize(from)?.filter(|most| *most != NONE))
    }
}

impl Loan {
    fn of(payload: &Value) -> Option<Self> {
        Self::deserialize(payload.get(FIELD)?).ok()
    }
}

/// The repository a job works on, and the one branch it may move.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    pub repo: String,
    pub branch: String,
}

impl Place {
    fn of(payload: &Value) -> Option<Self> {
        Self::deserialize(payload.get(GIT)?).ok()
    }

    /// Find a wrong name now, not on another computer later.
    pub async fn check(&self) -> Result<(), Failure> {
        let failed = |error: String| Failure::new(cli::Exit::Failed, error);
        let server = Server::open().await?;
        let db = server.service.connect().await;
        let db = db.map_err(|error| failed(error.to_string()))?;
        let found = server.service.forge.repository(&db, &self.repo).await;
        found.map(drop).map_err(|error| failed(error.to_string()))
    }
}

/// The repositories of this computer, for the jobs that name one and for the
/// passes of `psyche git`. `None` if it has none yet.
pub async fn repositories(hub: &Arc<Hub>) -> Result<Option<(Server, Router)>, Failure> {
    if !crate::git::in_use() {
        return Ok(None);
    }
    let server = Server::open().await?;
    let hub = hub.clone();
    let admit: Admit = Arc::new(move |pass| {
        let hub = hub.clone();
        Box::pin(async move {
            let job = hub.bearer(&pass).await.ok()?;
            let place = Place::of(&job.work.payload)?;
            Some(Caller::worker(job.work.id, place.repo, place.branch))
        })
    });
    let routes = router(server.service.clone(), Some(admit));
    Ok(Some((server, routes)))
}

pub fn payload(
    program: Program,
    loan: Option<&Loan>,
    place: Option<&Place>,
    inputs: Option<&Inputs>,
) -> Value {
    let mut payload = Value::from(program);
    if let Some(inputs) = inputs {
        payload[inputs::FIELD] = json!(inputs);
    }
    if let Some(place) = place {
        payload[GIT] = json!(place);
    }
    if let Some(loan) = loan {
        payload[FIELD] = json!(loan);
    }
    payload
}

/// Names the run in receipts. No other run of any job has the same name.
fn run_id(job: &Job, epoch: u64) -> Option<TokenId> {
    let node = &job.runs.get(&epoch)?.node;
    Some(TokenId::of(&format!("{node}/{epoch}/{}", job.work.id)))
}

/// What the present run of a job may use. `None` if the job has no loan.
fn granted(job: &Job) -> Option<(TokenId, Grant)> {
    let (loan, run) = (Loan::of(&job.work.payload)?, job.runs.get(&job.epoch)?);
    let grant = Grant {
        worker: run.node.clone(),
        // The relay knows a request by its run and its own ID. A run that starts
        // over may use the same IDs again.
        run: format!("{}.{}", job.work.id, job.epoch),
        models: loan.models,
        accounts: loan.accounts,
        max_tokens: loan.max_tokens,
        max_concurrent: loan.max_concurrent,
        expires_at_ms: run.claimed_at + LONGEST_HOURS * 3_600_000,
    };
    Some((run_id(job, job.epoch)?, grant))
}

/// Add the model tokens that each run used.
pub fn used(folder: &Path, job: &Job, shown: &mut Value) -> Result<(), Failure> {
    if Loan::of(&job.work.payload).is_none() {
        return Ok(());
    }
    let folder = folder.join(FOLDER);
    let used = spent(&folder)?;
    for epoch in job.runs.keys() {
        if let Some(id) = run_id(job, *epoch) {
            shown["runs"][epoch.to_string()]["model_tokens"] = json!(used(&id));
        }
    }
    Ok(())
}

/// The open accounts and their names.
type Open = (Arc<Relay>, Vec<String>);

/// Open the accounts of `PSYCHE_HUB` for jobs. `None` if the owner set none.
pub fn open(folder: &Path, at: IpAddr) -> Result<Option<Open>, String> {
    let Some(offered) = Offered::here()? else {
        return Ok(None);
    };
    // The hub has TLS, and its owner chose the address. Peers are checked too.
    bind::allowed(at, true, true).map_err(|why| why.to_string())?;
    let (limits, accounts) = (offered.limits, offered.accounts());
    let routes = offered.open(subscription::variable)?;
    let log = |line: &str| eprintln!("psyche: {line}");
    let relay = Relay::open(&folder.join(FOLDER), routes, limits, log);
    Ok(Some((relay.map_err(|why| why.to_string())?, accounts)))
}

/// How a program on the hub's own computer reaches it.
pub fn nearby(mut at: SocketAddr) -> String {
    if at.ip().is_unspecified() {
        at.set_ip(match at {
            SocketAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
            SocketAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
        });
    }
    format!("https://{at}")
}

/// The hub's side.
pub struct Lender {
    hub: Arc<Hub>,
    relay: Option<Arc<Relay>>,
    /// The passes that were used, to end their calls when they end.
    shown: Mutex<HashMap<TokenId, String>>,
}

fn refuse(error: Refusal) -> Response {
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::BAD_REQUEST);
    let record = None;
    (status, Json(Refused { error, record })).into_response()
}

impl Lender {
    pub fn new(hub: Arc<Hub>, relay: Option<Arc<Relay>>) -> Self {
        Self {
            hub,
            relay,
            shown: Mutex::default(),
        }
    }

    pub fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/riya/v1/{*rest}", any(call))
            .with_state(self.clone())
    }

    /// What a pass allows now. `None` if it is wrong, has ended or came with no loan.
    async fn known(&self, pass: &str) -> Result<Option<(TokenId, Grant)>, Error> {
        let job = match self.hub.bearer(pass).await {
            Ok(job) => job,
            Err(Error::Refused(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(granted(&job).filter(|(_, grant)| self.hub.now() < grant.expires_at_ms))
    }

    /// End the calls of every pass that has ended. Call this every second.
    pub async fn sweep(&self) {
        let Some(relay) = &self.relay else { return };
        let shown = || self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        let all: Vec<_> = shown()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (id, pass) in all {
            if matches!(self.hub.bearer(&pass).await, Err(Error::Refused(_))) {
                relay.stop_token(&id);
                shown().remove(&id);
            }
        }
    }

    pub async fn close(&self) {
        if let Some(relay) = &self.relay {
            relay.close().await;
        }
    }
}

async fn call(
    State(lender): State<Arc<Lender>>,
    ConnectInfo(Peer(from)): ConnectInfo<Peer>,
    request: Request,
) -> Response {
    // Every interface can include one that faces the internet.
    if !bind::private(from.ip()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let sent = request.headers().get(AUTHORIZATION);
    let sent = sent.and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "));
    let pass = sent.unwrap_or_default().to_owned();
    let Ok(known) = lender.known(&pass).await else {
        return refuse(Refusal::Unavailable);
    };
    let Some(relay) = &lender.relay else {
        return match known {
            // The worker then says that nothing is lent.
            Some(_) => Json(Routes { routes: Vec::new() }).into_response(),
            None => refuse(Refusal::Unauthorized),
        };
    };
    let id = known.as_ref().map(|(id, _)| id.clone());
    let reply = answer(relay, known, request).await;
    if let Some(id) = id {
        // After the call was admitted, so that the next sweep sees it even if
        // the pass ended while the request was still arriving.
        let mut shown = lender.shown.lock().unwrap_or_else(PoisonError::into_inner);
        shown.insert(id, pass);
    }
    reply.map(Body::new)
}

/// The worker's side: runs programs, with a way to the hub's models for a job
/// that has a loan, to its repository for one that names it, and with the files
/// that it was given.
pub struct Lending {
    programs: Arc<Processes>,
    hub: String,
    pin: Option<Digest>,
    cache: Arc<Cache>,
}

/// What a program needs until it ends.
struct Around {
    _tunnel: Tunnel,
    _inputs: Option<Brought>,
    _attributes: Option<tempfile::NamedTempFile>,
}

impl Lending {
    pub fn new(programs: Processes, hub: String, pin: Option<Digest>, cache: Cache) -> Self {
        Self {
            programs: Arc::new(programs),
            hub,
            pin,
            cache: Arc::new(cache),
        }
    }
}

impl Runner for Lending {
    fn run(&self, mut task: Task) -> BoxFuture<'static, Ended> {
        let (loan, place) = (Loan::of(&task.payload), Place::of(&task.payload));
        let inputs = Inputs::of(&task.payload);
        if loan.is_none() && place.is_none() && inputs.is_none() {
            return self.programs.run(task);
        }
        let (programs, hub, pin) = (self.programs.clone(), self.hub.clone(), self.pin.clone());
        let cache = self.cache.clone();
        Box::pin(async move {
            // Nothing has started yet, so a stop needs no further proof.
            let ready = tokio::select! {
                ready = async {
                    let tunnel = Tunnel::open(&hub, pin.as_ref()).await;
                    let tunnel = tunnel.map_err(|error| error.to_string())?;
                    prepare(&task, loan, place, inputs, tunnel, &cache).await
                } => ready,
                () = task.stopping() => {
                    return Ended::Terminated(Exit::note("it had not started"));
                }
            };
            match ready {
                Ok((_around, program)) => {
                    task.payload = program.into();
                    programs.run(task).await
                }
                Err(error) => Ended::Finished {
                    ok: false,
                    result: json!({ "error": error }),
                },
            }
        })
    }

    fn recover(&self, left: Left) -> BoxFuture<'static, Ended> {
        self.programs.recover(left)
    }
}

/// The program with everything `psyche` needs to call the hub's models, and `git`
/// to reach its repository. The pass goes into its environment only and is
/// written nowhere.
async fn prepare(
    task: &Task,
    loan: Option<Loan>,
    place: Option<Place>,
    inputs: Option<Inputs>,
    tunnel: Tunnel,
    cache: &Cache,
) -> Result<(Around, Program), String> {
    let mut payload = task.payload.clone();
    if let Some(fields) = payload.as_object_mut() {
        fields.remove(FIELD);
        fields.remove(GIT);
        fields.remove(inputs::FIELD);
    }
    let mut program: Program = serde_json::from_value(payload)
        .map_err(|error| format!("the payload is not a program: {error}"))?;
    let token = task.pass().map_err(|e| e.to_string())?;
    let mut around = Around {
        _tunnel: tunnel,
        _inputs: None,
        _attributes: None,
    };
    let url = around._tunnel.url().to_owned();
    if let Some(inputs) = inputs {
        let brought = cache.bring(&inputs, &url, &token).await?;
        let folder = brought.folder.path().to_string_lossy().into_owned();
        program.env.insert("PSYCHE_INPUTS".into(), folder);
        around._inputs = Some(brought);
    }
    if let Some(Place { repo, branch }) = place {
        // Git here brings and sends the files behind pointers as well.
        let attributes = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
        std::fs::write(&attributes, folder::attributes()).map_err(|e| e.to_string())?;
        let file = attributes.path().to_string_lossy().into_owned();
        let filter = crate::git::filter().map_err(|e| e.to_string())?;
        around._attributes = Some(attributes);
        for (name, value) in [
            ("PSYCHE_GIT_URL", format!("{url}/git/{repo}.git")),
            ("PSYCHE_GIT_BRANCH", branch),
            // Git sends the pass to this address and to no other.
            ("GIT_CONFIG_COUNT", "3".into()),
            ("GIT_CONFIG_KEY_0", format!("http.{url}/.extraHeader")),
            (
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {token}"),
            ),
            ("GIT_CONFIG_KEY_1", "core.attributesFile".into()),
            ("GIT_CONFIG_VALUE_1", file),
            (
                "GIT_CONFIG_KEY_2",
                format!("filter.{}.process", folder::FILTER),
            ),
            ("GIT_CONFIG_VALUE_2", filter),
            ("GIT_TERMINAL_PROMPT", "0".into()),
        ] {
            program.env.insert(name.into(), value);
        }
    }
    let Some(loan) = loan else {
        return Ok((around, program));
    };
    let connection = HubConnection {
        url,
        token,
        authority: None,
    };
    let route = route(&connection, &loan).await?;
    let main = loan.models.first().cloned().unwrap_or_default();
    let background = loan.models.get(1).unwrap_or(&main).clone();
    let format = Format::from(route.format).name().to_owned();
    for (name, value) in [
        ("PSYCHE_GATEWAY", "hub".into()),
        ("PSYCHE_FORMAT", format),
        ("PSYCHE_MODEL", main),
        ("PSYCHE_BACKGROUND_MODEL", background),
        ("RIYA_ACCOUNT", route.name),
        ("ICARUS_BASE_URL", connection.url),
        ("ICARUS_API_KEY", connection.token),
    ] {
        program.env.insert(name.into(), value);
    }
    Ok((around, program))
}

/// The route of the first account that the owner named for the job.
async fn route(connection: &HubConnection, loan: &Loan) -> Result<Route, String> {
    let mut tries = 1;
    let routes = loop {
        match connection.routes().await {
            Ok(routes) => break routes,
            Err(_) if tries < TRIES => tokio::time::sleep(Duration::from_secs(tries.into())).await,
            Err(ModelError::Fatal(why)) => return Err(why),
            Err(_) => return Err("the hub did not answer".into()),
        }
        tries += 1;
    };
    let wanted = |account: &String| {
        let name = account.split('/').next();
        routes
            .iter()
            .find(|route| Some(route.name.as_str()) == name)
    };
    loan.accounts.iter().find_map(wanted).cloned().ok_or_else(|| {
        let accounts = loan.accounts.join(", ");
        format!("the hub does not lend {accounts}. Name it in PSYCHE_HUB and start psyche fleet serve again")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loan_is_read_whole_or_not_at_all() {
        let program = || Program {
            argv: vec!["true".into()],
            dir: None,
            env: Default::default(),
        };
        let loan = Loan {
            models: vec!["m".into()],
            accounts: vec!["a".into()],
            max_tokens: Some(1),
            max_concurrent: 1,
        };
        // A job without models looks as it always did.
        assert_eq!(payload(program(), None, None, None), Value::from(program()));
        let mut lent = payload(program(), Some(&loan), None, None);
        assert_eq!(Loan::of(&lent), Some(loan));
        lent[FIELD]["more"] = json!(1);
        assert_eq!(Loan::of(&lent), None);
    }

    #[test]
    fn a_loan_without_a_cap_reaches_an_earlier_worker_and_stays_without_one() {
        /// What a worker of an earlier version reads.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        #[expect(dead_code, reason = "only its shape matters")]
        struct Earlier {
            models: Vec<String>,
            accounts: Vec<String>,
            max_tokens: u64,
            max_concurrent: usize,
        }
        let loan = |max_tokens| Loan {
            models: vec!["m".into()],
            accounts: vec!["a".into()],
            max_tokens,
            max_concurrent: 1,
        };
        for cap in [None, Some(500_000)] {
            let sent = json!(loan(cap)).to_string();
            serde_json::from_str::<Earlier>(&sent).unwrap();
            assert_eq!(serde_json::from_str::<Loan>(&sent).unwrap(), loan(cap));
        }
        let bare = json!({"models":["m"],"accounts":["a"],"max_concurrent":1});
        assert_eq!(Loan::deserialize(bare).unwrap(), loan(None));
    }

    #[test]
    fn a_second_run_on_the_same_computer_shares_no_requests_with_the_first() {
        let run = json!({"node":"n","claimed_at":0,"reports":0,"ended":false});
        let lend = json!({"models":["m"],"accounts":["a"],"max_tokens":1,"max_concurrent":1});
        let job = |epoch: u64| -> Job {
            let job = json!({"id":"j","payload":{"argv":["true"],"lend":lend},"phase":"running",
                "epoch":epoch,"lease_until":0,"assigned_at":0,"stop_at":null,
                "runs":{"1":run,"2":run},"acts":{},"result":null,"late":[],"decided":0,
                "receipts":0});
            serde_json::from_value(job).unwrap()
        };
        let [first, second] = [1, 2].map(|epoch| granted(&job(epoch)).unwrap());
        assert_eq!(first.1.worker, second.1.worker);
        assert_ne!(first.1.run, second.1.run);
        assert_ne!(first.0, second.0);
    }

    #[test]
    fn a_hub_on_every_interface_is_near_on_this_computer() {
        for (at, url) in [
            ("0.0.0.0:7", "https://127.0.0.1:7"),
            ("[::]:7", "https://[::1]:7"),
            ("192.168.1.5:7", "https://192.168.1.5:7"),
        ] {
            assert_eq!(nearby(at.parse().unwrap()), url);
        }
    }
}
