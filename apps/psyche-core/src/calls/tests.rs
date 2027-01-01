// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use serde_json::json;

const KEYS: [(&str, &str); 2] = [
    ("PSYCHE_KEY_ONE", "first-key-marker"),
    ("PSYCHE_KEY_TWO", "second-key-marker"),
];

fn read(table: Option<Value>, background: Option<&str>) -> Result<Calls, String> {
    Calls::read(|name| {
        Ok(match name {
            SETTING => table.as_ref().map(Value::to_string),
            MODEL => background.map(Into::into),
            _ => KEYS
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).into()),
        })
    })
}

fn plan_on(calls: &Calls, session: Format, riya: bool) -> Result<Plan, String> {
    calls.plan_with(session, None, riya)
}

fn plan(table: Value) -> Result<Plan, String> {
    plan_on(&read(Some(table), None)?, Format::Messages, false)
}

fn refused(table: Value) -> String {
    let error = plan(table).err().expect("refused");
    assert!(error.contains(SETTING), "{error}");
    assert!(!error.contains("marker"), "{error}");
    error
}

fn at(url: &str, format: &str, key: &str) -> Value {
    json!({"url":url, "wire_format":format, "api_key_env":key})
}

#[test]
fn without_a_table_every_kind_keeps_its_previous_settings() {
    for (configured, model) in [(None, "deepseek-flash-latest"), (Some("small"), "small")] {
        let calls = read(None, configured).unwrap();
        for format in [Format::Messages, Format::Responses] {
            let plan = plan_on(&calls, format, false).unwrap();
            assert_eq!(plan.format, format);
            assert!(plan.chat.is_none());
            for (call, effort) in [
                (CallKind::Summary, "low"),
                (CallKind::Extract, "none"),
                (CallKind::Organize, "low"),
                (CallKind::Dreamer, "high"),
                (CallKind::Reaction, "high"),
                (CallKind::World, "low"),
            ] {
                let route = plan.route(call);
                assert_eq!(route.profile, CallProfile::new(model, effort));
                assert!(route.endpoint.is_none());
            }
            // Pieria's own questions think a little too.
            assert_eq!(plan.background.profile, CallProfile::new(model, "low"));
            let legacy = plan.route(CallKind::Extract).profile_or("low");
            assert_eq!(legacy.effort, "low");
        }
        assert_eq!(calls.chat_max_output(), 32_768);
        assert!(calls.chat_thinking().is_none() && calls.chat_model().is_none());
        assert!(calls.hidden().is_empty());
    }
}

#[test]
fn each_field_falls_back_from_the_kind_to_the_background_to_the_default() {
    let plan = plan(json!({
        "background": {"model":"shared", "thinking":"medium", "max_output_tokens":6000,
            "endpoint":at("https://one.invalid", "openai-chat", "PSYCHE_KEY_ONE")},
        "extract": {"model":"tiny", "thinking":{"budget_tokens":1500}},
        "organize": {"thinking":"default"},
        "world": {"max_output_tokens":2000, "attempt_seconds":90, "total_seconds":240,
            "endpoint":at("https://two.invalid", "openai-responses", "PSYCHE_KEY_TWO")}
    }))
    .unwrap();
    let url = |call| {
        plan.route(call)
            .endpoint
            .as_ref()
            .unwrap()
            .http()
            .unwrap()
            .url
            .as_str()
    };
    let extract = &plan.route(CallKind::Extract).profile;
    assert_eq!(
        (extract.model.as_str(), extract.max_output),
        ("tiny", Some(6000))
    );
    assert_eq!(thinking::budget(extract.thinking.as_ref()), Some(1500));
    assert_eq!(url(CallKind::Extract), "https://one.invalid");
    // An explicit default overrides the shared effort.
    assert_eq!(plan.route(CallKind::Organize).profile.effort, "");
    let dreamer = &plan.route(CallKind::Dreamer).profile;
    assert_eq!(
        (dreamer.model.as_str(), dreamer.effort.as_str()),
        ("shared", "medium")
    );
    let world = plan.route(CallKind::World);
    assert_eq!(world.profile.max_output, Some(2000));
    let endpoint = world.endpoint.as_ref().unwrap().http().unwrap();
    assert_eq!(endpoint.url, "https://two.invalid");
    assert_eq!(endpoint.key, "second-key-marker");
    assert_eq!(world.profile.attempt_ms, Some(90_000));
    assert_eq!(world.profile.total_ms, Some(240_000));
    // Background settings never reach the conversation.
    assert!(plan.chat.is_none());
}

#[test]
fn a_meeting_follows_the_world_wherever_it_sets_nothing_of_its_own() {
    let one = || at("https://one.invalid", "openai-chat", "PSYCHE_KEY_ONE");
    let two = || at("https://two.invalid", "openai-responses", "PSYCHE_KEY_TWO");
    let world = json!({"model":"light", "thinking":"off", "max_output_tokens":2000,
        "attempt_seconds":90, "endpoint":one()});
    let background = json!({"model":"shared", "thinking":"high"});
    let routes = |table: Value| {
        let plan = plan(table).unwrap();
        [CallKind::World, CallKind::WorldMeeting].map(|call| {
            let route = plan.route(call);
            let url = route
                .endpoint
                .as_ref()
                .map(|e| e.http().unwrap().url.clone());
            (route.profile.clone(), url)
        })
    };
    // Whoever set only the world, or nothing, keeps one model for all of it.
    for table in [
        json!({}),
        json!({"background":background}),
        json!({"background":background, "world":world}),
    ] {
        let [day, meeting] = routes(table);
        assert_eq!(day, meeting);
    }

    let [day, meeting] = routes(json!({"background":background, "world":world,
        "world_meeting":{"model":"strong", "thinking":"medium", "endpoint":two()}}));
    assert_eq!(
        (day.0.model.as_str(), day.0.effort.as_str()),
        ("light", "none")
    );
    assert_eq!(day.1.as_deref(), Some("https://one.invalid"));
    let (profile, url) = meeting;
    assert_eq!(
        (profile.model.as_str(), profile.effort.as_str()),
        ("strong", "medium")
    );
    assert_eq!(
        (profile.max_output, profile.attempt_ms),
        (Some(2000), Some(90_000))
    );
    assert_eq!(url.as_deref(), Some("https://two.invalid"));

    // Without an entry for the world, a meeting alone can still have its own.
    let [day, meeting] = routes(json!({"world_meeting":{"model":"strong", "total_seconds":900}}));
    assert_eq!(day.0, CallProfile::new("deepseek-flash-latest", "low"));
    assert_eq!(meeting.0.model, "strong");
    assert_eq!(meeting.0.total_ms, Some(900_000));
}

#[test]
fn questions_outside_the_kinds_think_as_the_background_says() {
    let of = |table| plan(table).unwrap().background.profile;
    for (thinking, effort) in [("high", "high"), ("default", ""), ("off", "none")] {
        assert_eq!(
            of(json!({"background":{"thinking":thinking}})).effort,
            effort
        );
    }
    let budget = of(json!({"background":{"thinking":{"budget_tokens":1500}}}));
    assert_eq!(thinking::budget(budget.thinking.as_ref()), Some(1500));
    // Settings of one kind stay with it.
    let other = of(json!({"summary":{"thinking":"high"}}));
    assert_eq!((other.effort.as_str(), other.thinking), ("low", None));
}

#[test]
fn the_table_overrides_the_background_model_variable() {
    let calls = read(
        Some(json!({"background":{"model":"table"}})),
        Some("variable"),
    )
    .unwrap();
    let plan = plan_on(&calls, Format::Messages, false).unwrap();
    let mut routes = plan.kinds.values().chain([&plan.background]);
    assert!(routes.all(|route| route.profile.model == "table"));
    let error = read(None, Some(" \n")).err().unwrap();
    assert_eq!(error, "invalid PSYCHE_BACKGROUND_MODEL");
}

#[test]
fn chat_settings_apply_only_to_the_conversation() {
    let calls = read(
        Some(
            json!({"chat":{"model":"writer", "thinking":{"budget_tokens":2048},
            "max_output_tokens":16000,
            "endpoint":at("https://one.invalid", "anthropic-messages", "PSYCHE_KEY_ONE")}}),
        ),
        None,
    )
    .unwrap();
    assert_eq!(calls.chat_model(), Some("writer"));
    assert_eq!(calls.chat_format(), Some(Format::Messages));
    assert_eq!(calls.chat_max_output(), 16000);
    assert!(calls.chat_thinking().unwrap().1.is_some());
    let plan = |selected| calls.plan_with(Format::Messages, selected, false);
    let ready = plan(Some("openai-responses")).unwrap();
    assert_eq!(ready.format, Format::Responses);
    assert!(ready.route(CallKind::Extract).endpoint.is_none());
    // Nothing else names the format spoken at ICARUS_BASE_URL.
    assert!(plan(None).err().unwrap().contains("PSYCHE_FORMAT"));
    let error = calls
        .plan_with(Format::Responses, Some("openai-responses"), false)
        .err()
        .unwrap();
    assert!(error.contains("different wire format"));
}

#[test]
fn the_chat_output_limit_comes_from_the_table_then_the_variable() {
    let limit = |table: Option<u32>, variable: Option<&str>| {
        let table = table.map(|n| json!({"chat":{"max_output_tokens":n}}).to_string());
        Calls::read(|name| {
            Ok(match name {
                SETTING => table.clone(),
                MAX_OUTPUT => variable.map(Into::into),
                _ => None,
            })
        })
        .map(|calls| calls.chat_max_output())
    };
    assert_eq!(limit(None, None), Ok(32_768));
    assert_eq!(limit(None, Some("64000")), Ok(64_000));
    for table in [2_000, 128_000] {
        assert_eq!(limit(Some(table), None), Ok(table));
        assert_eq!(limit(Some(table), Some("64000")), Ok(table));
    }
    for wrong in ["", "0", "-1", "marker", "4294967296"] {
        let error = limit(None, Some(wrong)).unwrap_err();
        assert_eq!(error, "PSYCHE_MAX_OUTPUT must be a positive integer");
    }
}

/// The provider decides about a chosen setting when the call reaches it.
#[test]
fn a_chosen_thinking_setting_never_stops_a_plan_and_stays_as_it_is() {
    let on = |name: &str| json!({"subscription": name});
    let responses = at("https://one.invalid", "openai-responses", "PSYCHE_KEY_ONE");
    let messages = at(
        "https://one.invalid",
        "anthropic-messages",
        "PSYCHE_KEY_ONE",
    );
    for (model, endpoint) in [
        ("any", responses),
        ("claude-sonnet-5-6", messages),
        ("gpt-6.2-sol", on("chatgpt")),
        ("gpt-6.2-sol", on("codex")),
        ("claude-opus-5-6[1m]", on("claude")),
        ("gemini-4-carbon", on("antigravity")),
        ("grok-4.6", on("grok")),
    ] {
        for (chosen, effort, budget) in [
            (json!("default"), "", None),
            (json!("off"), "none", None),
            (json!("minimal"), "minimal", None),
            (json!("max"), "max", None),
            // Also one above the output limit.
            (json!({"budget_tokens":100}), "", Some(100)),
            (json!({"budget_tokens":4000}), "", Some(4000)),
        ] {
            let entry = json!({"model":model, "endpoint":endpoint, "thinking":chosen,
                "max_output_tokens":2000});
            let table = json!({"chat":entry, "background":entry, "extract":entry});
            let calls = Calls::read(|name| {
                Ok(match name {
                    SETTING => Some(table.to_string()),
                    "HOME" => Some("/nowhere".into()),
                    "PSYCHE_KEY_ONE" => Some("first-key-marker".into()),
                    _ => None,
                })
            })
            .unwrap();
            let session = calls.chat_format().unwrap();
            let plan = plan_on(&calls, session, false).unwrap();
            let chat = calls.chat_thinking().unwrap();
            for call in [CallKind::Extract, CallKind::Summary, CallKind::World] {
                let profile = &plan.route(call).profile;
                let sent = (profile.effort.clone(), profile.thinking.clone());
                assert_eq!(sent, chat, "{model} {chosen}");
                assert_eq!(profile.effort, effort, "{model} {chosen}");
                let tokens = thinking::budget(profile.thinking.as_ref());
                assert_eq!(tokens, budget, "{model} {chosen}");
            }
        }
    }
}

#[test]
fn unreadable_settings_are_refused_before_any_request() {
    for (table, reason) in [
        (
            json!({"world":{"attempt_seconds":0}}),
            "world.attempt_seconds must be a whole number",
        ),
        (
            json!({"world":{"attempt_seconds":60, "total_seconds":30}}),
            "must not exceed total_seconds",
        ),
        (
            json!({"extract":{"total_seconds":30}}),
            "extract.total_seconds applies only to world",
        ),
        (json!({"marker":{}}), "unknown call kind"),
        (json!({"judgment":{}}), "unknown call kind"),
        (
            json!({"world":{"thinking":"very high"}}),
            "world.thinking must be",
        ),
        (
            json!({"world":{"thinking":{"budget_tokens":-1}}}),
            "world.thinking must be",
        ),
        (json!({"world":{"max_output_tokens":0}}), "positive integer"),
        (
            json!({"world":{"max_output_tokens":4_294_967_296_u64}}),
            "positive integer",
        ),
        (json!({"world":{"model":" "}}), "world.model"),
        (json!({"world":{"marker":1}}), "unknown setting"),
        (json!({"world":"marker"}), "world must be an object"),
        (json!(["marker"]), "JSON object"),
    ] {
        let error = refused(table);
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn an_endpoint_is_one_unit_and_its_errors_never_show_a_key() {
    let valid = at("https://one.invalid/v1/", "openai-chat", "PSYCHE_KEY_ONE");
    for (field, value, reason) in [
        ("url", Value::Null, ".url"),
        ("wire_format", json!("marker"), ".wire_format"),
        ("api_key_env", json!("sk-marker"), "PSYCHE_KEY_"),
        ("api_key_env", json!("PSYCHE_KEY_"), "PSYCHE_KEY_"),
        ("api_key_env", json!("ICARUS_API_KEY"), "PSYCHE_KEY_"),
        ("api_key_env", json!("PSYCHE_KEY_THREE"), "no usable key"),
        ("api_key", json!("marker"), "unknown setting"),
    ] {
        let mut endpoint = valid.clone();
        endpoint[field] = value;
        let error = refused(json!({"extract":{"endpoint":endpoint}}));
        assert!(error.contains(reason), "{error}");
    }
    for missing in ["url", "wire_format", "api_key_env"] {
        let mut endpoint = valid.clone();
        endpoint.as_object_mut().unwrap().remove(missing);
        assert!(refused(json!({"extract":{"endpoint":endpoint}})).contains(missing));
    }
    let mut direct = at("https://one.invalid", "openai-responses", "PSYCHE_KEY_ONE");
    direct["account"] = json!("research");
    assert!(refused(json!({"extract":{"endpoint":direct}})).contains("only to openai-chat"));

    let calls = read(Some(json!({"extract":{"endpoint":valid}})), None).unwrap();
    assert_eq!(calls.hidden(), ["https://one.invalid", "first-key-marker"]);
    assert!(calls.probe().is_ok());
    let plain = at("http://one.invalid", "openai-chat", "PSYCHE_KEY_ONE");
    let calls = read(Some(json!({"extract":{"endpoint":plain}})), None).unwrap();
    let error = calls.probe().unwrap_err();
    assert!(error.contains("extract.endpoint") && !error.contains("one.invalid"));
}

#[test]
fn a_subscription_serves_one_kind_or_everything() {
    let on = |table: Option<Value>, gateway: Option<&str>| {
        Calls::read(|name| {
            Ok(match name {
                SETTING => table.as_ref().map(Value::to_string),
                "PSYCHE_GATEWAY" => gateway.map(Into::into),
                "PSYCHE_HOME" => Some("/state".into()),
                _ => None,
            })
        })
    };
    let subscribed = |endpoint: &Option<Endpoint>| matches!(endpoint, Some(Endpoint::Subscription(s)) if s.provider == Provider::Claude);
    let table = json!({"world":{"model":"haiku","endpoint":{"subscription":"claude"}}});
    let one = on(Some(table), None).unwrap();
    assert!(one.hidden().is_empty());
    let plan = plan_on(&one, Format::Messages, false).unwrap();
    assert!(subscribed(&plan.route(CallKind::World).endpoint));
    assert!(plan.route(CallKind::Extract).endpoint.is_none() && plan.chat.is_none());

    let all = on(None, Some("claude-subscription")).unwrap();
    assert_eq!(all.chat_format(), Some(Format::Messages));
    let plan = plan_on(&all, Format::Messages, false).unwrap();
    assert!(subscribed(&plan.chat) && subscribed(&plan.background.endpoint));
    for call in CallKind::ALL {
        assert!(subscribed(&plan.route(call).endpoint));
    }
    assert_eq!(plan.background.profile.model, "haiku");

    for endpoint in [
        json!({"subscription":"marker"}),
        json!({"subscription":"claude","url":"https://marker.invalid"}),
        json!({"subscription":1}),
    ] {
        let error = refused(json!({"extract":{"endpoint":endpoint}}));
        assert!(error.contains("endpoint.subscription"), "{error}");
    }
}

#[test]
fn chatgpt_sol_extracts_at_low_unless_somebody_chose_otherwise() {
    let resolve = |thinking: Option<&str>| {
        let mut table =
            json!({"background":{"model":"gpt-6.2-sol","endpoint":{"subscription":"chatgpt"}}});
        if let Some(value) = thinking {
            table["extract"] = json!({"thinking":value});
        }
        let calls = Calls::read(|name| {
            Ok(match name {
                SETTING => Some(table.to_string()),
                "PSYCHE_HOME" => Some("/state".into()),
                _ => None,
            })
        })?;
        plan_on(&calls, Format::Responses, false)
    };
    for (chosen, expected) in [
        (None, "low"),
        (Some("default"), ""),
        (Some("high"), "high"),
        (Some("off"), "none"),
        (Some("minimal"), "minimal"),
    ] {
        assert_eq!(
            resolve(chosen)
                .unwrap()
                .route(CallKind::Extract)
                .profile
                .effort,
            expected
        );
    }
}

#[test]
fn claude_models_that_always_think_extract_at_low_unless_off_was_chosen() {
    let plan = |table: serde_json::Value, format| {
        let calls = Calls::read(|name| Ok((name == SETTING).then(|| table.to_string())))?;
        plan_on(&calls, format, false)
    };
    let effort = |table, format| {
        plan(table, format).map(|plan| plan.route(CallKind::Extract).profile.effort.clone())
    };
    let (messages, responses) = (Format::Messages, Format::Responses);
    let table = |model: &str| json!({"background":{"model":model}});
    assert_eq!(effort(table("claude-sonnet-5-6"), messages).unwrap(), "low");
    assert_eq!(effort(table("claude-haiku-5-5"), messages).unwrap(), "none");
    // Another protocol has another rule.
    assert_eq!(
        effort(table("claude-sonnet-5-6"), responses).unwrap(),
        "none"
    );
    let mut chosen = table("claude-sonnet-5-6");
    chosen["extract"] = json!({"thinking":"off"});
    assert_eq!(effort(chosen, messages).unwrap(), "none");
}

#[test]
fn each_connection_says_what_its_models_are_known_to_take() {
    let one = at("https://one.invalid", "openai-chat", "PSYCHE_KEY_ONE");
    let plan = plan(json!({
        "background": {"model":"shared"},
        "extract": {"model":"elsewhere", "endpoint":one}
    }))
    .unwrap();
    let elsewhere = &plan.route(CallKind::Extract).endpoint;
    assert!(plan.chat.is_none() && elsewhere.is_some());
    assert_eq!(plan.format_of(elsewhere), Format::Responses);
    assert!(plan.suits(&plan.chat, "shared", "low", None));
    assert!(!plan.suits(&plan.chat, "claude-fable-5", "none", None));
    assert!(plan.suits(elsewhere, "claude-fable-5", "none", None));
}

#[test]
fn background_work_prefers_value_and_keeps_the_usual_model_as_its_spare() {
    use crate::cloud::tests::{bricks, pass};
    let read = |settings: &[(&str, String)], services: &[Service]| {
        let lookup = |name: &str| {
            let found = settings.iter().find(|(key, _)| *key == name);
            let home = (name == "HOME").then(|| "/nowhere".to_owned());
            Ok(found.map(|(_, value)| value.clone()).or(home))
        };
        Calls::read_with(lookup, services).unwrap()
    };
    let background = |calls: &Calls| {
        let plan = plan_on(calls, Format::Messages, false).unwrap();
        let routes: Vec<_> = [CallKind::Summary, CallKind::Extract, CallKind::World]
            .iter()
            .map(|call| {
                let route = plan.route(*call);
                (
                    route.profile.clone(),
                    route.endpoint.clone(),
                    route.spare.clone(),
                )
            })
            .collect();
        routes
    };
    let (both, claude) = (
        [pass(), bricks()],
        ("PSYCHE_GATEWAY", "claude-subscription".to_owned()),
    );
    for (settings, usual) in [
        (vec![], "deepseek-flash-latest"),
        (vec![claude.clone()], "haiku"),
    ] {
        for (profile, endpoint, spare) in background(&read(&settings, &both)) {
            assert_eq!(profile.model, "deepseek-v4.1-flash-value");
            assert!(matches!(
                endpoint,
                Some(Endpoint::Service(Service::Coral(_)))
            ));
            // The service holds a request for two minutes before it answers.
            assert!(profile.attempt_ms.unwrap() > 120_000);
            assert!(profile.total_ms >= profile.attempt_ms);
            let spare = spare.unwrap();
            assert_eq!(spare.profile.model, usual);
            assert!(spare.spare.is_none() && spare.profile.attempt_ms.is_none());
            assert!(!matches!(spare.endpoint, Some(Endpoint::Service(_))));
        }
        // Without this key nothing changes.
        for services in [&[][..], &both[..1]] {
            for (profile, _, spare) in background(&read(&settings, services)) {
                assert_eq!(profile.model, usual);
                assert!(spare.is_none() && profile.attempt_ms.is_none());
            }
        }
    }
    // A model that the owner chose stays alone.
    for own in [
        (MODEL, "small".to_owned()),
        (SETTING, json!({"extract":{"model":"small"}}).to_string()),
    ] {
        for (profile, endpoint, spare) in background(&read(&[own], &both)) {
            assert_ne!(profile.model, "deepseek-v4.1-flash-value");
            assert!(endpoint.is_none() && spare.is_none());
        }
    }
    // The spare follows the conversation to another provider.
    let calls = read(&[claude], &both);
    let moved = calls.through(Endpoint::Service(pass()));
    let plan = plan_on(&moved, Format::Responses, false).unwrap();
    for route in [plan.route(CallKind::Summary), plan.route(CallKind::World)] {
        let (profile, spare) = (&route.profile, &route.spare);
        assert_eq!(profile.model, "deepseek-v4.1-flash-value");
        assert_eq!(
            spare.as_ref().unwrap().profile.model,
            "deepseek/deepseek-v4.1-flash"
        );
    }
}

/// Calls on this subscription, as the gateway setting alone chooses it.
fn subscribed(gateway: &str, table: Option<Value>, services: &[Service]) -> Result<Calls, String> {
    let lookup = |name: &str| {
        Ok(match name {
            SETTING => table.as_ref().map(Value::to_string),
            "PSYCHE_GATEWAY" => Some(format!("{gateway}-subscription")),
            "HOME" => Some("/nowhere".into()),
            _ => None,
        })
    };
    Calls::read_with(lookup, services)
}

#[test]
fn clients_without_a_switch_for_thinking_extract_at_low_by_default() {
    for client in ["antigravity", "grok"] {
        let plan = |table| plan_on(&subscribed(client, table, &[])?, Format::Messages, false);
        let usual = plan(None).unwrap();
        // None of them is a setting that the client is known to refuse.
        for route in usual.routes() {
            let (profile, endpoint) = (&route.profile, &route.endpoint);
            let (effort, thinking) = (&profile.effort, profile.thinking.as_ref());
            assert!(usual.suits(endpoint, &profile.model, effort, thinking));
        }
        let extract = &usual.route(CallKind::Extract).profile;
        assert_eq!((&*extract.effort, &extract.thinking), ("low", &None));
        for (chosen, effort) in [("default", ""), ("high", "high"), ("off", "none")] {
            let plan = plan(Some(json!({"extract":{"thinking":chosen}}))).unwrap();
            assert_eq!(plan.route(CallKind::Extract).profile.effort, effort);
        }
    }
    // This client refuses a level for a model that has none, so a level that
    // nobody chose stays out where the model is not known.
    for (model, usual) in [("gemini-4-neon", "low"), ("orchestrator", "")] {
        for (thinking, effort) in [(None, usual), (Some("low"), "low")] {
            let table = json!({"background":{"model":model, "thinking":thinking}});
            let table: Value =
                serde_json::from_str(&table.to_string().replace(",\"thinking\":null", "")).unwrap();
            let calls = subscribed("antigravity", Some(table), &[]).unwrap();
            let plan = plan_on(&calls, Format::Messages, false).unwrap();
            for call in [CallKind::Summary, CallKind::Extract] {
                assert_eq!(plan.route(call).profile.effort, effort, "{model}");
            }
        }
    }
}

#[test]
fn a_setting_for_coralbricks_never_stops_a_session_whose_spare_cannot_take_it() {
    use crate::cloud::tests::bricks;
    for table in [
        json!({"extract":{"thinking":"off"}}),
        json!({"background":{"thinking":"off"}}),
    ] {
        let calls = subscribed("antigravity", Some(table), &[bricks()]).unwrap();
        let plan = plan_on(&calls, Format::Messages, false).unwrap();
        let route = plan.route(CallKind::Extract);
        assert_eq!(route.profile.effort, "none");
        let spare = route.spare.as_ref().unwrap();
        assert_eq!(spare.profile.model, "gemini-4-hydrogen");
        assert_eq!(spare.profile.effort, "low");
    }
}

/// Whatever the owner sets for whatever kind of call, the session starts and the
/// value reaches the provider, which alone says whether it takes it.
#[test]
fn every_thinking_setting_starts_and_goes_out_as_chosen() {
    let clients = [
        ("antigravity", Format::Messages),
        ("chatgpt", Format::Responses),
        ("claude", Format::Messages),
        ("codex", Format::Responses),
        ("grok", Format::Messages),
        ("grok-direct", Format::Responses),
    ];
    let words = [
        "default", "off", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
    ];
    let mut settings: Vec<_> = words.into_iter().map(|word| json!(word)).collect();
    settings.extend([json!({"budget_tokens":2048}), json!({"budget_tokens":0})]);
    for (client, format) in clients {
        for call in CallKind::ALL {
            for set in &settings {
                let why = format!("{client} {} {set}", call.name());
                let calls = subscribed(client, Some(json!({call.name():{"thinking":set}})), &[]);
                let calls = calls.expect(&why);
                let plan = plan_on(&calls, format, false).expect(&why);
                let chosen = match set {
                    Value::String(word) => Thinking::parse(word).unwrap(),
                    set => Thinking::BudgetTokens(set["budget_tokens"].as_u64().unwrap() as u32),
                };
                let sent = if call == CallKind::Chat {
                    calls.chat_thinking().expect(&why)
                } else {
                    let profile = &plan.route(call).profile;
                    (profile.effort.clone(), profile.thinking.clone())
                };
                assert_eq!(sent, chosen.settings(), "{why}");
            }
        }
    }
}
