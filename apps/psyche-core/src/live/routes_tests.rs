// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::calls::Calls;
use serde_json::json;
use std::{collections::HashMap, path::Path};

/// A computer with these settings, whose person has the home folder `home`.
fn lookup(home: &Path, extra: &[(&str, String)]) -> Box<Lookup> {
    let mut values: HashMap<String, String> = extra
        .iter()
        .map(|(name, value)| ((*name).into(), value.clone()))
        .collect();
    values.insert("HOME".into(), home.to_str().unwrap().into());
    values.insert(
        "PSYCHE_HOME".into(),
        home.join("psyche").to_str().unwrap().into(),
    );
    Box::new(move |name| Ok(values.get(name).cloned()))
}

fn kinds() -> (&'static str, String) {
    let far = json!({"url":"https://far.invalid","wire_format":"anthropic-messages","api_key_env":"PSYCHE_KEY_FAR"});
    (
        "PSYCHE_CALL_KINDS",
        json!({
            "background": {"model":"small"},
            "extract": {"model":"claude-opus-5-6","endpoint":far},
            "dreamer": {"model":"vendor/slash","endpoint":far}
        })
        .to_string(),
    )
}

fn plan(lookup: &Lookup) -> Plan {
    Calls::read(lookup)
        .unwrap()
        .plan_with(Format::Responses, None, false)
        .unwrap()
}

fn opening() -> Opening {
    use psys_types::{ChildGrant, Lane, Limits, Owner, SessionKey};
    Opening {
        affinity: SessionKey {
            owner: Owner::new("a", "b", "c").unwrap(),
            name: "s".into(),
        },
        format: Format::Responses,
        model: "near".into(),
        effort: "none".into(),
        thinking: None,
        max_output: 4096,
        lane: Lane("chat".into()),
        fixed: String::new(),
        tail: String::new(),
        grant: ChildGrant {
            tools: vec![],
            folder: "/".into(),
            limits: Limits {
                turns: 1,
                retries: 0,
                deaths: 0,
                all_deaths: 0,
                ms: 1,
            },
        },
        tools: vec![],
        shape: None,
        parent: None,
    }
}

fn routes(lookup: Box<Lookup>) -> Routes {
    Routes {
        lookup,
        ..Routes::new("same")
    }
}

fn hint(model: Option<&str>, effort: Option<&str>) -> WorkerSpec {
    WorkerSpec {
        model: model.map(Into::into),
        effort: effort.map(Into::into),
        ..WorkerSpec::new("scout", "look")
    }
}

/// An official client and its sign-in, as its own installer leaves them.
fn sign_in(home: &Path, folder: &str, file: &str, content: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let folder = home.join(folder);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(file), content).unwrap();
    let client = folder.join("client");
    std::fs::write(&client, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&client, std::fs::Permissions::from_mode(0o700)).unwrap();
    client.to_str().unwrap().into()
}

const CLAUDE: &str = r#"{"claudeAiOauth":{}}"#;
const AGY_TOKEN: &str = "antigravity-oauth-token-unified";

#[test]
fn the_catalog_lists_only_what_works_and_always_reads_the_same() {
    let home = tempfile::tempdir().unwrap();
    let alone = lookup(home.path(), &[]);
    let text = |lookup: &Lookup| catalog(&lanes(&plan(lookup), lookup), "near", placing(lookup));
    assert_eq!(text(&*alone), "\nModels here: deepseek-flash-latest, near.");

    let claude = sign_in(home.path(), ".claude", ".credentials.json", CLAUDE);
    let grok = sign_in(home.path(), ".grok", "auth.json", "{}");
    let agy = sign_in(home.path(), ".gemini/antigravity-cli", AGY_TOKEN, "{}");
    let all = lookup(
        home.path(),
        &[
            kinds(),
            ("PSYCHE_KEY_FAR", "far-key-marker".into()),
            ("PSYCHE_CLAUDE_CLI", claude),
            ("PSYCHE_GROK_CLI", grok),
            ("PSYCHE_ANTIGRAVITY_BIN", agy),
        ],
    );
    let expected = "\nModels here: near, small. On other connections, as model or connection/model:\
        \nantigravity: claude-opus-5-5, claude-sonnet-5-5, gemini-4-carbon, gemini-4-hydrogen, gemini-4-neon, gemini-helium\
        \nclaude: claude-fable-5-2, claude-haiku-5-5, claude-opus-5-6, claude-sonnet-5-6\
        \nfar-e5707b: claude-opus-5-6, vendor/slash\
        \ngrok: grok-4.5, grok-4.6\
        \nWithout a model, these roles choose one:\
        \nbuilder (implementation, design and mixed or unclear work): claude-opus-5-6";
    for _ in 0..3 {
        assert_eq!(text(&*all), expected);
    }
    // Every provider this build knows takes part, whether signed in or not.
    let lanes = lanes(&plan(&*all), &*all);
    for provider in Provider::ALL {
        assert!(lanes.iter().any(|lane| lane.provider() == Some(provider)));
    }
}

#[test]
fn a_hint_reaches_one_connection_and_keeps_what_it_names() {
    let home = tempfile::tempdir().unwrap();
    let claude = sign_in(home.path(), ".claude", ".credentials.json", CLAUDE);
    let agy = sign_in(home.path(), ".gemini/antigravity-cli", AGY_TOKEN, "{}");
    let settings = [
        kinds(),
        ("PSYCHE_KEY_FAR", "far-key-marker".into()),
        ("PSYCHE_CLAUDE_CLI", claude),
        ("PSYCHE_ANTIGRAVITY_BIN", agy),
    ];
    let lookup_all = lookup(home.path(), &settings);
    let plan = plan(&*lookup_all);
    let routes = routes(lookup_all);
    let parent = opening();
    let choose = |model, effort| routes.choose(&plan, &parent, &hint(model, effort));
    let chosen = |model, effort| {
        let chosen = choose(model, effort).unwrap();
        (
            chosen.connection,
            chosen.model,
            chosen.effort,
            chosen.format,
        )
    };
    let (near, far) = (Format::Responses, Format::Messages);
    for ((model, effort), expected) in [
        ((None, Some("high")), (None, "near", "high", near)),
        ((Some("near"), None), (None, "near", "none", near)),
        ((Some("small"), Some("low")), (None, "small", "low", near)),
        // The configured connection comes before the subscription.
        (
            (Some("claude-opus-5-6"), Some("low")),
            (Some("far-e5707b"), "claude-opus-5-6", "low", far),
        ),
        (
            (Some("claude/claude-opus-5-6"), Some("low")),
            (Some("claude"), "claude-opus-5-6", "low", far),
        ),
        (
            (Some("vendor/slash"), None),
            (Some("far-e5707b"), "vendor/slash", "none", far),
        ),
        (
            (Some("far-e5707b/vendor/slash"), None),
            (Some("far-e5707b"), "vendor/slash", "none", far),
        ),
        // An older model is not in the list and still works by name.
        (
            (Some("claude-opus-4-8"), Some("low")),
            (Some("claude"), "claude-opus-4-8", "low", far),
        ),
        // The client of this subscription cannot turn thinking off.
        (
            (Some("gemini-4-neon"), None),
            (Some("antigravity"), "gemini-4-neon", "", far),
        ),
        (
            (Some("gemini-4-neon"), Some("xhigh")),
            (Some("antigravity"), "gemini-4-neon", "xhigh", far),
        ),
        // Off is no setting of this model there, so the provider decides.
        (
            (Some("far-e5707b/claude-opus-5-6"), None),
            (Some("far-e5707b"), "claude-opus-5-6", "", far),
        ),
        // A level that the call names goes out as it is.
        (
            (Some("far-e5707b/claude-opus-5-6"), Some("off")),
            (Some("far-e5707b"), "claude-opus-5-6", "none", far),
        ),
        (
            (Some("claude/claude-sonnet-5-6"), Some("ultra")),
            (Some("claude"), "claude-sonnet-5-6", "ultra", far),
        ),
        (
            (Some("gemini-4-carbon"), Some("xhigh")),
            (Some("antigravity"), "gemini-4-carbon", "xhigh", far),
        ),
        ((None, Some("ultra")), (None, "near", "ultra", near)),
        // So does a model that no list knows: to its maker, to the connection
        // that the call names or else to the conversation's own.
        (
            (Some("claude-opus-9"), Some("low")),
            (Some("claude"), "claude-opus-9", "low", far),
        ),
        (
            (Some("claude/new-model"), Some("low")),
            (Some("claude"), "new-model", "low", far),
        ),
        ((Some("nobody"), None), (None, "nobody", "none", near)),
    ] {
        let (name, model_name, level, format) = expected;
        assert_eq!(
            chosen(model, effort),
            (
                name.map(Into::into),
                model_name.into(),
                level.into(),
                format
            ),
            "{model:?} {effort:?}"
        );
    }
    for (model, effort, why) in [
        (Some("grok-4.6"), None, "provider not signed in"),
        (Some("gpt-6.2-sol"), None, "provider not signed in"),
        (None, Some("more than that"), BAD_EFFORT),
    ] {
        assert_eq!(choose(model, effort).unwrap_err(), why, "{model:?}");
    }
}

#[test]
fn a_connection_opens_once_and_only_under_its_recorded_name() {
    let home = tempfile::tempdir().unwrap();
    let client = sign_in(home.path(), ".claude", ".credentials.json", CLAUDE);
    let settings = [("PSYCHE_CLAUDE_CLI", client)];
    let lookup = lookup(home.path(), &settings);
    let plan = plan(&*lookup);
    let routes = routes(lookup);
    let none = Connections::none();
    let mut route = ChildRoute {
        format: Format::Messages,
        model: "claude-opus-5-6".into(),
        effort: String::new(),
        thinking: None,
        connection: Some("claude".into()),
        fallback: None,
    };
    let connect = |route: &ChildRoute| routes.connect(&plan, &none, route).map(|_| ()).err();
    assert_eq!(connect(&route), None);
    assert_eq!(connect(&route), None);
    assert_eq!(routes.opened.lock().unwrap().len(), 1);
    route.format = Format::Responses;
    assert_eq!(connect(&route), Some(NO_CONNECTION));
    route.format = Format::Messages;
    route.connection = Some("gone".into());
    assert_eq!(connect(&route), Some(NO_CONNECTION));
    // Signing out closes it, also for a child that used it before.
    route.connection = Some("claude".into());
    std::fs::remove_file(home.path().join(".claude/.credentials.json")).unwrap();
    assert_eq!(connect(&route), Some("provider not signed in"));
}

/// Two addresses that share one key.
fn shared_key(home: &Path, kinds: &[(&str, &str)]) -> Box<Lookup> {
    let endpoint = |url: &str| json!({"url":url,"wire_format":"anthropic-messages","api_key_env":"PSYCHE_KEY_CLAUDE"});
    let table: HashMap<_, _> = kinds
        .iter()
        .map(|(kind, url)| (*kind, json!({"model":"far","endpoint":endpoint(url)})))
        .collect();
    let key = ("PSYCHE_KEY_CLAUDE", "far-key-marker".into());
    lookup(
        home,
        &[("PSYCHE_CALL_KINDS", json!(table).to_string()), key],
    )
}

#[test]
fn a_recorded_name_never_leads_to_another_address() {
    let home = tempfile::tempdir().unwrap();
    let (one, two) = ("https://one.invalid", "https://two.invalid");
    let names = |kinds: &[(&str, &str)]| -> Vec<String> {
        let lookup = shared_key(home.path(), kinds);
        let lanes = lanes(&plan(&*lookup), &*lookup).into_iter();
        let keyed = lanes.filter(|lane| matches!(lane.endpoint, Some(Endpoint::Http(_))));
        keyed.map(|lane| lane.name).collect()
    };
    let both = names(&[("extract", one), ("organize", two)]);
    assert_eq!(both.len(), 2);
    assert_ne!(both[0], both[1]);
    assert_eq!(names(&[("extract", one)]), both[..1]);
    assert_eq!(names(&[("extract", two)]), both[1..]);
    // A subscription keeps its own name, whatever a key is called.
    assert!(both.iter().all(|name| Provider::parse(name).is_none()));

    let lookup = shared_key(home.path(), &[("extract", two)]);
    let plan = plan(&*lookup);
    let mut route = ChildRoute {
        format: Format::Messages,
        model: "far".into(),
        effort: String::new(),
        thinking: None,
        connection: Some(both[0].clone()),
        fallback: None,
    };
    let routes = routes(lookup);
    let connect = |route: &ChildRoute| routes.connect(&plan, &Connections::none(), route).err();
    assert_eq!(connect(&route), Some(NO_CONNECTION));
    route.connection = Some(both[1].clone());
    assert_eq!(connect(&route), None);
}

#[test]
fn only_an_inherited_effort_gives_way_to_what_the_client_is_known_to_take() {
    let home = tempfile::tempdir().unwrap();
    let claude = sign_in(home.path(), ".claude", ".credentials.json", CLAUDE);
    let grok = sign_in(home.path(), ".grok", "auth.json", "{}");
    let lookup = lookup(
        home.path(),
        &[("PSYCHE_CLAUDE_CLI", claude), ("PSYCHE_GROK_CLI", grok)],
    );
    let plan = plan(&*lookup);
    let routes = routes(lookup);
    for (inherited, model) in [("minimal", "claude-opus-5-6"), ("none", "grok-4.6")] {
        let mut parent = opening();
        parent.effort = inherited.into();
        let chosen = routes.choose(&plan, &parent, &hint(Some(model), None));
        // The parent's own setting gives way to the provider's default.
        assert_eq!(chosen.unwrap().effort, "", "{model}");
    }
    let asked = hint(Some("claude-opus-5-6"), Some("minimal"));
    let chosen = routes.choose(&plan, &opening(), &asked).unwrap();
    assert_eq!(chosen.effort, "minimal");
}

/// Claude and Antigravity signed in, with a key for each optional service.
fn placed(home: &Path, extra: &[(&str, String)]) -> Routes {
    let claude = sign_in(home, ".claude", ".credentials.json", CLAUDE);
    let mut settings = vec![("PSYCHE_CLAUDE_CLI", claude)];
    settings.extend(extra.iter().cloned());
    routes(lookup(home, &settings))
}

fn plan_with(services: &[crate::cloud::Service], lookup: &Lookup) -> Plan {
    let calls = Calls::read_with(lookup, services).unwrap();
    let format = calls.chat_format().unwrap_or(Format::Responses);
    calls.plan_with(format, None, false).unwrap()
}

#[test]
fn a_role_goes_to_its_model_and_everything_else_stays_with_the_parent() {
    use crate::cloud::tests::{bricks, pass};
    let home = tempfile::tempdir().unwrap();
    let codex = home.path().join(".codex");
    std::fs::create_dir(&codex).unwrap();
    let auth = json!({"auth_mode":"chatgpt","tokens":{"access_token":"a","account_id":"b"}});
    std::fs::write(codex.join("auth.json"), auth.to_string()).unwrap();
    let routes = placed(home.path(), &[]);
    let choose = |services: &[_], role: &str, model: Option<&str>, effort: Option<&str>| {
        let plan = plan_with(services, &*routes.lookup);
        let mut spec = hint(model, effort);
        spec.role = Some(role.into());
        let chosen = routes.choose(&plan, &opening(), &spec).unwrap();
        (chosen.connection, chosen.model, chosen.effort)
    };
    let both = [pass(), bricks()];
    for (role, connection, model, effort) in [
        ("light", "chatgpt", "gpt-6-luna", "medium"),
        ("operator", "chatgpt", "gpt-6.2-sol", "medium"),
        ("scout", "omp-pass", "deepseek/deepseek-v4.1-flash", "high"),
        ("batch", "coralbricks", "deepseek-v4.1-flash-value", "high"),
        ("builder", "claude", "claude-opus-5-6", "high"),
        (" Reviewer ", "chatgpt", "gpt-6.3-astra", "medium"),
        (
            "reverser",
            "coralbricks",
            "deepseek-v4.1-flash-abliterated",
            "high",
        ),
    ] {
        let expected = (Some(connection.into()), model.into(), effort.into());
        assert_eq!(choose(&both, role, None, None), expected, "{role}");
    }
    // With one service only, its model does both kinds of searching.
    assert_eq!(
        choose(&both[1..], "scout", None, None).1,
        "deepseek-v4.1-flash-value"
    );
    assert_eq!(
        choose(&both[..1], "batch", None, None).1,
        "deepseek/deepseek-v4.1-flash"
    );
    // What the call names counts more than its role.
    let own = choose(&both, "builder", Some("gpt-6.2-sol"), Some("low"));
    assert_eq!((&*own.1, &*own.2), ("gpt-6.2-sol", "low"));
    assert_eq!(choose(&both, "builder", None, Some("low")).2, "low");
    // Another role, or one whose model is nowhere here, follows the parent.
    let parent = (None, "near".into(), "none".into());
    for role in ["historian", "reverser"] {
        assert_eq!(choose(&both[..1], role, None, None), parent, "{role}");
    }

    let text = |services: &[_]| {
        let plan = plan_with(services, &*routes.lookup);
        catalog(&lanes(&plan, &*routes.lookup), "near", true)
    };
    let all = text(&both);
    for known in &PLACEMENTS {
        assert!(all.contains(&format!("\n{} (", known.role)), "{all}");
    }
    assert!(all.contains("\nomp-pass: deepseek/deepseek-v4.1-flash, "));
    assert!(!all.contains("marker") && !text(&[]).contains("scout"));
}

#[tokio::test]
async fn a_chosen_provider_keeps_every_role_and_a_resting_service_says_so() {
    use crate::cloud::Service;
    use psys_outlets::model::Model;
    let home = tempfile::tempdir().unwrap();
    let pin = ("PSYCHE_GATEWAY", "claude-subscription".to_owned());
    for (extra, model) in [(vec![], "claude-opus-5-6"), (vec![pin], "near")] {
        let routes = placed(home.path(), &extra);
        let mut spec = hint(None, None);
        spec.role = Some("builder".into());
        let plan = plan_with(&[], &*routes.lookup);
        let chosen = routes.choose(&plan, &opening(), &spec).unwrap();
        assert_eq!(chosen.model, model);
    }

    // The parent hears why, and no other model takes the place unsaid.
    let routes = placed(home.path(), &[]);
    // Nobody listens there.
    let nowhere = coralbricks::Coral::new("coral-key-marker", Some("http://127.0.0.1:1"));
    let service = Service::Coral(nowhere.ok().unwrap());
    let plan = plan_with(std::slice::from_ref(&service), &*routes.lookup);
    let mut spec = hint(None, None);
    spec.role = Some("batch".into());
    assert!(routes.choose(&plan, &opening(), &spec).is_ok());
    let gateway = service.open("same").unwrap();
    let lane = psys_types::Lane("chat".into());
    let request = psys_types::Request {
        model: coralbricks::VALUE.into(),
        effort: "none".into(),
        thinking: None,
        max_output: 16,
        affinity: psys_types::Affinity::Lane(lane.clone()),
        lane,
        tools: vec![],
        instructions: Default::default(),
        messages: vec![psys_types::ConversationItem {
            role: psys_types::Role::User,
            blocks: vec![psys_types::Block::Text("Hi.".into())],
        }],
        shape: None,
    };
    let wire = gateway.wire(&request).unwrap();
    let _ = gateway.send(&wire, &psys_types::Cancel::default()).await;
    let refused = routes.choose(&plan, &opening(), &spec);
    assert_eq!(refused.unwrap_err(), RESTING);
}
