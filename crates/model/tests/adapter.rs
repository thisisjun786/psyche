// SPDX-License-Identifier: AGPL-3.0-only
//! Two very different products use one adapter. Nothing here reaches a provider.
mod stand_in;

use psys_model::{
    Clock, Connection, Gateway, Provider, SignIn, Subscription,
    adapter::{
        Access, AccountId, Adapter, AdapterError, Health, ModelEntry, ModelId, Probe, RiyaAdapter,
        State, Withheld,
    },
    capability::{Registration, Registry, standard},
    chatgpt::codex_signed_in,
};
use psys_outlets::{
    BoxFuture, Cancel,
    capability::{
        Capability, Change, Failure, Lane, Output, Reason, Subject, Trial, Trouble, Verdict,
    },
    thinking::Protocol,
};
use psys_types::At;
use serde_json::json;
use stand_in::{Able, MODEL, able, registration, registry, route};
use std::{
    path::Path,
    sync::{Arc, atomic::Ordering},
};

const KEY: &str = "sk-test-only-credential";

fn model(lane: Lane) -> Registration {
    registration(route(lane), standard(lane))
}

fn id(lane: Lane) -> ModelId {
    ModelId {
        lane,
        model: MODEL.into(),
        name: "main".into(),
        route_kind: route(lane).route_kind,
    }
}

async fn register(registry: &Registry, model: &Registration, subject: &dyn Subject) {
    let cancel = Cancel::default();
    registry.register(model, subject, &cancel).await.unwrap();
}

/// All five lanes, registered and connected. The first probes are not counted.
async fn five(folder: &Path) -> (RiyaAdapter, Arc<Able>) {
    let registry = registry(folder).0;
    let subject = Arc::new(Able::default());
    let mut adapter = RiyaAdapter::new(Some(registry.clone()));
    for lane in Lane::ALL {
        register(&registry, &model(lane), &*subject).await;
        adapter
            .connect("example", model(lane), subject.clone())
            .unwrap();
    }
    subject.asked.store(0, Ordering::Relaxed);
    (adapter, subject)
}

fn entry(adapter: &dyn Adapter, lane: Lane) -> ModelEntry {
    let models = adapter.models().unwrap().models;
    models.into_iter().find(|m| m.id.lane == lane).unwrap()
}

/// Shows nothing. It pins its models in code and only wants to know whether
/// each one can do what its job needs.
struct Quiet {
    jobs: Vec<(&'static str, ModelId, Capability)>,
}

impl Quiet {
    fn ready(&self, adapter: &dyn Adapter) -> Vec<&'static str> {
        let models = adapter.models().unwrap().models;
        let able = |wanted: &ModelId, option: &Capability| {
            let mut own = models.iter().filter(|model| model.id == *wanted);
            own.any(|model| model.connected && model.options.contains(option))
        };
        let jobs = self.jobs.iter().filter(|(_, id, need)| able(id, need));
        jobs.map(|(job, ..)| *job).collect()
    }
}

/// Shows everything as data for a settings screen and has two buttons.
struct Screen;

impl Screen {
    fn draw(&self, adapter: &dyn Adapter) -> serde_json::Value {
        json!({"accounts": adapter.accounts(), "models": adapter.models().unwrap()})
    }

    async fn press_check(&self, adapter: &dyn Adapter, id: &ModelId) -> Health {
        adapter.check(id, &Cancel::default()).await.unwrap()
    }

    async fn press_probe(&self, adapter: &dyn Adapter, id: &ModelId) -> ModelEntry {
        adapter.reprobe(id, &Cancel::default()).await.unwrap()
    }
}

#[tokio::test]
async fn a_product_without_settings_and_one_with_them_share_one_adapter() {
    let folder = tempfile::tempdir().unwrap();
    let (mut adapter, subject) = five(folder.path()).await;
    adapter.add_key("example", "work", Some(KEY)).unwrap();
    let adapter: &dyn Adapter = &adapter;

    let quiet = Quiet {
        jobs: vec![
            ("talk", id(Lane::Text), Capability::Tools),
            ("search", id(Lane::Embed), Capability::EmbedAsked),
            (
                "think cheaply",
                id(Lane::Text),
                Capability::ThinkingBudget(1),
            ),
        ],
    };
    assert_eq!(quiet.ready(adapter), ["talk", "search"]);
    assert_eq!(subject.asked(), 0);

    let drawn = Screen.draw(adapter);
    assert_eq!(drawn["accounts"][0]["state"], "ready");
    assert_eq!(drawn["models"]["models"].as_array().unwrap().len(), 5);
    assert_eq!(subject.asked(), 0);
    let health = Screen.press_check(adapter, &id(Lane::Rerank)).await;
    assert_eq!((health, subject.asked()), (Health::Answering, 1));
    let probed = Screen.press_probe(adapter, &id(Lane::Rerank)).await;
    assert_eq!((probed.probe, subject.asked()), (Probe::Current, 2));
}

#[tokio::test]
async fn every_lane_lists_only_proven_options_and_what_went_stale() {
    /// Accepts thinking off and thinks anyway.
    struct Stubborn;
    impl Subject for Stubborn {
        fn ask<'a>(
            &'a self,
            trial: &'a Trial,
            _cancel: &'a Cancel,
        ) -> BoxFuture<'a, Result<Output, Trouble>> {
            Box::pin(async move {
                let mut output = able(trial);
                if let Output::Text(answer) = &mut output {
                    answer.thinking = true;
                    answer.thinking_tokens = Some(50);
                    answer.output_tokens = Some(55);
                }
                Ok(output)
            })
        }
    }
    let folder = tempfile::tempdir().unwrap();
    let registry = registry(folder.path()).0;
    let mut adapter = RiyaAdapter::new(Some(registry.clone()));
    for lane in Lane::ALL {
        let mut model = model(lane);
        // The provider's own description must not add an option.
        model.metadata = Some(r#"{"supports":["thinking_budget","top"]}"#.into());
        register(&registry, &model, &Stubborn).await;
        model.route.client_version = Some("2.0.0".into());
        adapter
            .connect("example", model, Arc::new(Stubborn))
            .unwrap();
    }
    let models = adapter.models().unwrap().models;
    let lanes: Vec<_> = models.iter().map(|model| model.id.lane).collect();
    assert_eq!(lanes, Lane::ALL);
    for model in &models {
        // The host has not registered the new version, and it shows already.
        assert_eq!(model.probe, Probe::Stale(vec![Change::ClientVersion]));
        assert_eq!(model.provider.as_deref(), Some("example"));
        let mut proven = standard(model.id.lane);
        proven.retain(|option| *option != Capability::ThinkingOff);
        assert_eq!(model.options, proven);
    }
    let thinks = Withheld {
        option: Capability::ThinkingOff,
        reason: Reason::Failed(Failure::StillThinking),
    };
    assert_eq!(models[0].withheld, [thinks]);
}

#[tokio::test]
async fn options_proven_at_another_address_are_not_offered() {
    let folder = tempfile::tempdir().unwrap();
    let (mut adapter, subject) = five(folder.path()).await;
    let mut moved = model(Lane::Embed);
    moved.route.provider_or_endpoint = "elsewhere".into();
    adapter.connect("example", moved, subject.clone()).unwrap();
    let entry = entry(&adapter, Lane::Embed);
    assert_eq!(entry.probe, Probe::Stale(vec![Change::Endpoint]));
    assert_eq!((entry.options.len(), entry.withheld.len()), (0, 2));
    let id = entry.id;
    let entry = adapter.reprobe(&id, &Cancel::default()).await.unwrap();
    assert_eq!((entry.options.len(), entry.withheld.len()), (2, 0));
}

#[tokio::test]
async fn an_option_added_after_the_probe_is_withheld_until_it_is_tried() {
    let folder = tempfile::tempdir().unwrap();
    let (mut adapter, subject) = five(folder.path()).await;
    let mut more = model(Lane::Embed);
    let added = Capability::Dimensions(1024);
    more.options.push(added.clone());
    adapter.connect("example", more, subject.clone()).unwrap();
    let entry = entry(&adapter, Lane::Embed);
    assert_eq!(entry.options, standard(Lane::Embed));
    let untried = Withheld {
        option: added.clone(),
        reason: Reason::Unverified,
    };
    assert_eq!((entry.withheld, subject.asked()), (vec![untried], 0));
    let entry = adapter.reprobe(&entry.id, &Cancel::default()).await;
    assert!(entry.unwrap().options.contains(&added));
}

#[tokio::test]
async fn an_option_that_failed_itself_does_not_name_the_failure_of_the_base() {
    let folder = tempfile::tempdir().unwrap();
    let registry = registry(folder.path()).0;
    register(&registry, &model(Lane::Text), &Able::default()).await;
    let mut record = registry.records().unwrap().remove(0);
    let results = [
        (Capability::Answer, Failure::Rejected),
        (Capability::ThinkingOff, Failure::StillThinking),
    ];
    for (option, failure) in &results {
        let mut tried = record.options.iter_mut();
        let tried = tried.find(|tried| tried.option == *option).unwrap();
        tried.verdict = Verdict::Failed(*failure);
        assert_eq!(record.offers(option), Err(Reason::Failed(*failure)));
    }
    // It was proven, but no request works without the base.
    let base = Err(Reason::Failed(Failure::Rejected));
    assert_eq!(record.offers(&Capability::Tools), base);
}

#[tokio::test]
async fn looking_sends_nothing_and_a_request_probes_once() {
    let folder = tempfile::tempdir().unwrap();
    let (adapter, subject) = five(folder.path()).await;
    let cancel = Cancel::default();
    let runs = || {
        let records = registry(folder.path()).0.records().unwrap();
        records.iter().map(|record| record.runs).collect::<Vec<_>>()
    };
    for _ in 0..3 {
        adapter.models().unwrap();
        adapter.accounts();
    }
    assert_eq!((subject.asked(), runs()), (0, vec![1; 5]));

    // A check asks one question and leaves the results alone.
    for lane in Lane::ALL {
        assert_eq!(
            adapter.check(&id(lane), &cancel).await,
            Ok(Health::Answering)
        );
    }
    assert_eq!(
        (subject.asked.swap(0, Ordering::Relaxed), runs()),
        (5, vec![1; 5])
    );

    // One run is one trial per option, in the chosen lane only.
    adapter.reprobe(&id(Lane::Decision), &cancel).await.unwrap();
    assert_eq!(subject.asked(), standard(Lane::Decision).len());
    assert_eq!(runs(), [1, 1, 1, 2, 1]);
}

#[tokio::test]
async fn a_failing_connection_is_reported_and_keeps_its_results() {
    let folder = tempfile::tempdir().unwrap();
    let (adapter, subject) = five(folder.path()).await;
    let before = adapter.models().unwrap();
    subject.down.store(true, Ordering::Relaxed);
    let (text, cancel) = (id(Lane::Text), Cancel::default());
    assert_eq!(adapter.check(&text, &cancel).await, Ok(Health::NoAnswer));
    adapter.reprobe(&text, &cancel).await.unwrap();
    assert_eq!(adapter.models().unwrap(), before);
    cancel.cancel();
    subject.asked.store(0, Ordering::Relaxed);
    let stopped = adapter.check(&text, &cancel).await;
    assert_eq!(
        (stopped, subject.asked()),
        (Err(AdapterError::Cancelled), 0)
    );
}

#[tokio::test]
async fn new_unreadable_and_foreign_results_are_told_apart() {
    let folder = tempfile::tempdir().unwrap();
    let cancel = Cancel::default();
    let subject = Arc::new(Able::default());
    let registry = registry(folder.path()).0;
    let mut adapter = RiyaAdapter::new(Some(registry.clone()));
    let own = model(Lane::Rerank);
    adapter
        .connect("example", own.clone(), subject.clone())
        .unwrap();
    assert_eq!(entry(&adapter, Lane::Rerank).probe, Probe::Never);
    assert!(entry(&adapter, Lane::Rerank).options.is_empty());
    // The button also works before the host registered the model.
    let known = adapter.reprobe(&id(Lane::Rerank), &cancel).await.unwrap();
    assert_eq!((known.options.len(), subject.asked()), (1, 1));

    for file in std::fs::read_dir(folder.path()).unwrap() {
        let file = file.unwrap().path();
        if file.extension().is_some_and(|kind| kind == "json") {
            std::fs::write(file, "{").unwrap();
        }
    }
    assert_eq!(entry(&adapter, Lane::Rerank).probe, Probe::Damaged);
    let mut other = RiyaAdapter::new(Some(registry.clone()));
    assert_eq!(other.models().unwrap().unreadable, 1);
    adapter.reprobe(&id(Lane::Rerank), &cancel).await.unwrap();

    // Another program's model is listed, but this one cannot ask it.
    other
        .connect("example", model(Lane::Embed), subject)
        .unwrap();
    let foreign = entry(&other, Lane::Rerank);
    assert!(!foreign.connected && foreign.provider.is_none());
    assert_eq!(foreign.options, [Capability::Rank]);
    for result in [
        other.check(&foreign.id, &cancel).await.err(),
        other.reprobe(&foreign.id, &cancel).await.err(),
    ] {
        assert_eq!(result, Some(AdapterError::Unknown));
    }
}

fn subscription(folder: &Path) -> Subscription {
    let sign_in = |account: &str| SignIn {
        account: account.into(),
        directory: Some(folder.join(account)),
        managed: true,
    };
    Subscription {
        provider: Provider::ChatGpt,
        sign_ins: vec![sign_in("home"), sign_in("office")],
        pin: None,
        order: vec![],
        program: None,
        state: Some(folder.join("state")),
        oauth: None,
        cutoff: Default::default(),
    }
}

#[test]
fn accounts_say_how_they_sign_in_and_what_is_missing() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("key");
    let reference = format!("RIYA_FILE:{}", file.display());
    let mut adapter = RiyaAdapter::default();
    adapter.add_key("local", "none", None).unwrap();
    adapter.add_key("example", "inline", Some(KEY)).unwrap();
    adapter
        .add_key("example", "file", Some(&reference))
        .unwrap();
    let chain = Some("RIYA_KEYCHAIN:psyche-test-only/never-stored");
    adapter.add_key("example", "chain", chain).unwrap();
    adapter
        .add_subscription(subscription(folder.path()))
        .unwrap();
    let state = |at: usize| {
        let account = adapter.accounts().swap_remove(at);
        (account.access, account.state)
    };
    assert_eq!(state(0), (Access::Open, State::Ready));
    assert_eq!(state(1), (Access::Key, State::Ready));
    assert_eq!(state(2), (Access::KeyFile, State::Missing));
    std::fs::write(&file, "two words").unwrap();
    assert_eq!(state(2), (Access::KeyFile, State::Unusable));
    std::fs::write(&file, KEY).unwrap();
    assert_eq!(state(2), (Access::KeyFile, State::Ready));
    // Nobody opened the keychain to show this.
    assert_eq!(state(3), (Access::Keychain, State::NotChecked));
    assert_eq!(state(4), (Access::SignIn, State::SignInNeeded));

    let again = adapter.add_key("example", "file", Some(KEY));
    assert_eq!(again, Err(AdapterError::Invalid));
    let again = adapter.add_subscription(subscription(folder.path()));
    assert_eq!(again, Err(AdapterError::Invalid));
    let nobody = AccountId {
        provider: "example".into(),
        account: "nobody".into(),
    };
    assert_eq!(adapter.check_account(&nobody), Err(AdapterError::Unknown));
}

struct Still;
impl Clock for Still {
    fn now(&self) -> At {
        At(1)
    }
}

#[tokio::test]
async fn no_output_or_error_repeats_a_secret() {
    const FILE_KEY: &str = "file-only-credential";
    const TOKEN: &str = "token-only-credential";
    let folder = tempfile::tempdir().unwrap();
    let private = folder.path().to_str().unwrap();
    let key_file = folder.path().join("key");
    std::fs::write(&key_file, FILE_KEY).unwrap();
    // A sign-in that holds a token.
    std::fs::create_dir(folder.path().join("home")).unwrap();
    let tokens = json!({"access_token": TOKEN, "account_id": "private-id"});
    let auth = json!({"auth_mode": "chatgpt", "tokens": tokens}).to_string();
    std::fs::write(folder.path().join("home/auth.json"), auth).unwrap();
    assert!(codex_signed_in(&folder.path().join("home")));
    let mut signed_in = subscription(folder.path());
    signed_in.sign_ins[0].managed = false;

    let registry = registry(&folder.path().join("records")).0;
    let mut adapter = RiyaAdapter::new(Some(registry));
    adapter.add_key("example", "inline", Some(KEY)).unwrap();
    let reference = format!("RIYA_FILE:{}", key_file.display());
    adapter
        .add_key("example", "file", Some(&reference))
        .unwrap();
    // Someone pasted the key where a label belongs.
    adapter
        .add_key(KEY, &format!("my-{KEY}"), Some(KEY))
        .unwrap();
    adapter.add_subscription(signed_in).unwrap();

    // A refused port, so that every send fails without a provider.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let connection = Connection {
        protocol: Protocol::Chat,
        url: format!("http://127.0.0.1:{port}/private-path/v1"),
        key: KEY.into(),
        account: "private-account".into(),
    };
    let gateway =
        Gateway::open_connection(&connection, "same".into(), Arc::new(Still), |_| {}).unwrap();
    let gateway = Arc::new(gateway);
    let route = gateway.route_key(MODEL).await.unwrap();
    let mut errors = Vec::new();
    let mut model = registration(route.clone(), vec![Capability::Answer]);
    model.metadata = Some(format!("{{\"note\":\"{KEY}\"}}"));
    adapter.connect("example", model, gateway).unwrap();

    let (id, cancel) = (
        adapter.models().unwrap().models[0].id.clone(),
        Cancel::default(),
    );
    let health = adapter.check(&id, &cancel).await;
    assert_eq!(health, Ok(Health::NoAnswer));
    let probed = adapter.reprobe(&id, &cancel).await.unwrap();
    // The records folder cannot be read now.
    let broken = folder.path().join("file");
    std::fs::write(&broken, "").unwrap();
    let broken = RiyaAdapter::new(Some(Registry::new(broken, |_| {})));
    errors.extend(broken.models().err());
    assert_eq!(errors.last(), Some(&AdapterError::Storage));

    let accounts = adapter.accounts();
    assert_eq!(accounts[2].id.account, "[hidden 3]");
    let checked = adapter.check_account(&accounts[2].id);
    assert_eq!(checked.as_ref(), Ok(&accounts[2]));
    let models = adapter.models().unwrap();
    let mut shown = json!([accounts, models, probed, errors]).to_string();
    shown += &format!("{accounts:?}{models:?}{probed:?}{health:?}{errors:?}");
    shown.extend(errors.iter().map(ToString::to_string));
    for secret in [
        KEY,
        FILE_KEY,
        TOKEN,
        "private-id",
        private,
        "private-path",
        "127.0.0.1",
        "private-account",
    ] {
        assert!(!shown.contains(secret), "{secret}");
    }
}

#[tokio::test]
async fn a_placeholder_key_may_also_be_a_name_or_an_option() {
    // Local servers take any key, so people write a short word there.
    for key in ["none", "local", "o"] {
        let folder = tempfile::tempdir().unwrap();
        let registry = registry(folder.path()).0;
        let mut adapter = RiyaAdapter::new(Some(registry.clone()));
        let connection = Connection {
            protocol: Protocol::Chat,
            url: "http://127.0.0.1:9/v1".into(),
            key: key.into(),
            account: key.into(),
        };
        let gateway =
            Gateway::open_connection(&connection, "same".into(), Arc::new(Still), |_| {}).unwrap();
        let gateway = Arc::new(gateway);
        let route = gateway.route_key(&format!("{key}-model")).await.unwrap();
        let mut model = registration(route, vec![Capability::Effort("none".into())]);
        model.name = key.into();
        let cancel = Cancel::default();
        let record = registry.register(&model, &*gateway, &cancel).await.unwrap();
        assert_eq!(record.name, key);
        adapter.connect(key, model, gateway).unwrap();
        let shown = &adapter.models().unwrap().models[0];
        assert_eq!(shown.provider.as_deref(), Some(key));
        assert_eq!(shown.id.name, key);
        assert_eq!(shown.id.model, format!("{key}-model"));
    }
}

#[test]
fn the_adapter_knows_no_job_of_any_product() {
    let sources = [
        include_str!("../../outlets/src/adapter.rs"),
        include_str!("../src/adapter.rs"),
    ];
    // Split names such as `ChatModel` and `world_model` into their words.
    let mut words = String::new();
    for letter in sources.concat().chars() {
        if letter.is_uppercase() || !letter.is_alphanumeric() {
            words.push(' ');
        }
        words.extend(letter.to_lowercase());
    }
    let words: Vec<_> = words
        .split(|c: char| !c.is_alphanumeric())
        .map(|word| word.strip_suffix('s').unwrap_or(word))
        .collect();
    assert!(words.contains(&"model"));
    for job in [
        "chat",
        "dream",
        "dreamer",
        "world",
        "role",
        "persona",
        "companion",
        "background",
        "cradle",
        "moirai",
    ] {
        assert!(!words.contains(&job), "{job}");
    }
}
