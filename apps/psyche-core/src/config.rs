// SPDX-License-Identifier: AGPL-3.0-only
use crate::calls::Calls;
use psys_cognition::mind::engine::ExtractSourceFilter;
use psys_model::keychain::{Entry, KeychainError};
use psys_outlets::outlets::{Heard, Outlet};
use std::{
    env,
    ffi::{OsStr, OsString},
    path::PathBuf,
};

pub use psys_types::Format;

// Keep the endpoint and key out of debug output.
pub struct ModelConfig {
    pub model: String,
    /// `None` when an official subscription answers instead.
    pub gateway: Option<Gateway>,
    pub format: Format,
}

/// Gateway settings are also needed when the model comes from a saved session.
pub struct Gateway {
    /// API root without a trailing slash or final `/v1` segment.
    pub base_url: String,
    pub api_key: String,
}

// Short credentials can be ordinary words or even single letters.
// This limit applies only when credentials are redacted from error texts.
pub(crate) fn mask_credential(value: &str) -> bool {
    value.len() >= 8
}

impl Gateway {
    /// Values to redact from error texts.
    #[must_use]
    pub fn into_hidden(self) -> Vec<String> {
        let mut hidden = vec![self.base_url];
        if mask_credential(&self.api_key) {
            hidden.push(self.api_key);
        }
        hidden
    }
}

/// Add the key behind every keychain reference to the values to redact. Call this
/// before opening a session. Later reads by RIYA reuse the same key.
///
/// # Errors
/// Fails if the system keychain does not release a referenced key. Every key it
/// did release is still added.
pub(crate) fn mask_keychain(hidden: &mut Vec<String>) -> Result<(), String> {
    let (mut keys, mut refused) = (Vec::new(), None);
    for entry in hidden
        .iter()
        .filter_map(|value| Entry::from_reference(value))
    {
        match entry.and_then(|entry| entry.key()) {
            Ok(key) => keys.push(key),
            Err(why) => refused = Some(why),
        }
    }
    hidden.extend(keys);
    match refused {
        None => Ok(()),
        Some(why @ KeychainError::Missing) => Err(format!("{why}. Store it with psyche key set")),
        Some(why) => Err(why.to_string()),
    }
}

/// Read `PSYCHE_CALL_KINDS` before opening a session or a store.
///
/// # Errors
/// Names the wrong setting without repeating its value.
pub fn check_calls() -> Result<(), String> {
    let calls = Calls::from_env()?;
    // Opening a connection cannot say why the keychain refused.
    mask_keychain(&mut calls.hidden())?;
    calls.probe()
}

/// A URL without trailing slashes or a final `/v1`.
pub(crate) fn root(url: &str) -> &str {
    let root = url.trim_end_matches('/');
    root.strip_suffix("/v1")
        .unwrap_or(root)
        .trim_end_matches('/')
}

/// The shared gateway, or `None` when `PSYCHE_GATEWAY` names a subscription or
/// an optional service.
///
/// # Errors
/// Names the wrong setting without repeating its value.
pub fn gateway() -> Result<Option<Gateway>, &'static str> {
    gateway_from(|name| env::var(name).ok())
}

fn gateway_from(lookup: impl Fn(&str) -> Option<String>) -> Result<Option<Gateway>, &'static str> {
    if crate::subscription::selected(&lookup)?.is_some() {
        return Ok(None);
    }
    if lookup("PSYCHE_GATEWAY").is_some_and(|name| crate::cloud::title_of(&name).is_some()) {
        return Ok(None);
    }
    const INVALID_ROOT: &str = "missing or invalid ICARUS_BASE_URL";
    let url = lookup("ICARUS_BASE_URL").ok_or(INVALID_ROOT)?;
    let root = root(&url);
    if root.trim().is_empty() || url.contains(char::is_control) {
        return Err(INVALID_ROOT);
    }
    let built_in = lookup("PSYCHE_GATEWAY").is_some_and(|v| v == "RIYA" || v == "riya");
    let api_key = lookup("ICARUS_API_KEY")
        .or_else(|| {
            // RIYA makes the same choice when it opens the connection.
            let account = built_in.then(|| lookup("RIYA_ACCOUNT"))??;
            Some(Entry::for_account(&account).ok()?.reference())
        })
        .filter(|key| !key.trim().is_empty() && !key.contains(char::is_control))
        .ok_or("missing or invalid ICARUS_API_KEY")?;
    Ok(Some(Gateway {
        base_url: root.to_owned(),
        api_key,
    }))
}

pub fn home() -> Result<PathBuf, &'static str> {
    home_from(|name| env::var_os(name))
}

pub(crate) fn home_from(
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf, &'static str> {
    if let Some(path) = lookup("PSYCHE_HOME").filter(|path| !path.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    lookup("HOME")
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(path).join(".psyche"))
        .ok_or("set PSYCHE_HOME or HOME")
}

/// Resolve the CLI selection first, then PSYCHE_ENGINES, in canonical order.
///
/// # Errors
/// Rejects unknown, empty or repeated names and combining `none` with names.
pub fn engines(value: Option<&str>) -> Result<Vec<String>, &'static str> {
    engines_from(value, env::var_os("PSYCHE_ENGINES").as_deref())
}

fn engines_from(
    value: Option<&str>,
    configured: Option<&std::ffi::OsStr>,
) -> Result<Vec<String>, &'static str> {
    let selection = match (value, configured) {
        (Some(list), _) => list,
        (None, Some(list)) => list.to_str().ok_or("PSYCHE_ENGINES must be UTF-8")?,
        (None, None) => "pieria,moirai",
    };
    let names = engine_names(selection)?;
    Ok(names.into_iter().flatten().map(String::from).collect())
}

/// What memory adds to one message at most, unless the owner chooses. Every
/// note stays in the conversation, so its size counts again on each request.
pub(crate) const HEARD_CHARS: usize = 12_000;

/// The most that memory adds to one message, in characters. Unset keeps
/// [`HEARD_CHARS`]. The largest value is that of the engine.
pub(crate) fn recall_chars(value: Option<&OsStr>) -> Result<Option<usize>, &'static str> {
    value
        .map(|value| {
            value
                .to_str()
                .and_then(|n| n.parse().ok())
                .filter(|n| (1..=Heard::MAX_CHARS).contains(n))
                .ok_or("PSYCHE_RECALL_CHARS must be a number from 1 to 32000")
        })
        .transpose()
}

/// Which original lines memory extraction reads. Unset leaves out what lookups printed.
pub(crate) fn extract_sources(value: Option<&OsStr>) -> Result<ExtractSourceFilter, &'static str> {
    value.map_or(Ok(ExtractSourceFilter::default()), |value| {
        value.to_str().and_then(|name| name.parse().ok()).ok_or(
            "PSYCHE_EXTRACT_SOURCE_FILTER must be without_lookups, all, person_and_actions, person_only or none",
        )
    })
}

const ENGINES: [&str; 3] = ["pieria", "moirai", "clotho"];

pub(crate) fn engine_names(
    selection: &str,
) -> Result<[Option<&'static str>; ENGINES.len()], &'static str> {
    let mut enabled = [None; ENGINES.len()];
    if selection == "none" {
        return Ok(enabled);
    }
    for name in selection.split(',') {
        // Two engines keep their names from before Brand v1.1 in code.
        let selected = match name {
            "lachesis" => "pieria",
            "atropos" => "moirai",
            "cradle" => "clotho",
            name => name,
        };
        let (engine, slot) = ENGINES
            .into_iter()
            .zip(&mut enabled)
            .find(|(engine, _)| *engine == selected)
            .ok_or("use lachesis, atropos, clotho or none alone for --engines or PSYCHE_ENGINES")?;
        if slot.replace(engine).is_some() {
            return Err("duplicate engine in --engines or PSYCHE_ENGINES");
        }
    }
    Ok(enabled)
}

pub fn model(selected: Option<&str>) -> Result<ModelConfig, &'static str> {
    model_with_default(selected, None)
}

pub(crate) fn model_with_default(
    selected: Option<&str>,
    default: Option<&str>,
) -> Result<ModelConfig, &'static str> {
    let calls = Calls::from_env().map_err(|_| "invalid PSYCHE_CALL_KINDS")?;
    model_from(|name| match name {
        "PSYCHE_MODEL" => selected
            .or(calls.chat_model())
            .map(str::to_owned)
            .or_else(|| env::var(name).ok())
            .or_else(|| default.map(str::to_owned)),
        "PSYCHE_FORMAT" if let Some(format) = calls.chat_format() => Some(format.name().into()),
        _ => env::var(name).ok(),
    })
}

fn model_from(lookup: impl Fn(&str) -> Option<String>) -> Result<ModelConfig, &'static str> {
    let model = lookup("PSYCHE_MODEL")
        .filter(|value| !value.trim().is_empty() && !value.contains(char::is_control))
        .ok_or("missing or invalid PSYCHE_MODEL")?;
    let format = match lookup("PSYCHE_FORMAT").as_deref() {
        Some("anthropic-messages") => Format::Messages,
        Some("openai-responses") => Format::Responses,
        None if model.to_ascii_lowercase().contains("opus") => Format::Messages,
        None if model.to_ascii_lowercase().contains("astra") => Format::Responses,
        _ => return Err("set PSYCHE_FORMAT to anthropic-messages or openai-responses"),
    };
    Ok(ModelConfig {
        model,
        format,
        gateway: gateway_from(lookup)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_can_lower_the_space_for_memory_but_not_raise_it() {
        let read = |value: &str| recall_chars(Some(OsStr::new(value)));
        assert_eq!(recall_chars(None), Ok(None));
        assert_eq!(read("6000"), Ok(Some(6_000)));
        assert_eq!(read("32000"), Ok(Some(Heard::MAX_CHARS)));
        for value in ["", "0", "32001", "-1", "4k"] {
            assert!(read(value).is_err(), "{value}");
        }
    }

    #[test]
    fn extraction_leaves_out_lookups_unless_a_known_filter_is_named() {
        let read = |value: &str| extract_sources(Some(OsStr::new(value)));
        let default = ExtractSourceFilter::WithoutLookups;
        assert_eq!(extract_sources(None), Ok(default));
        assert_eq!(read("all"), Ok(ExtractSourceFilter::All));
        assert_eq!(
            read("person_and_actions"),
            Ok(ExtractSourceFilter::PersonAndActions)
        );
        assert_eq!(read("none"), Ok(ExtractSourceFilter::None));
        for value in ["", "off", "Person_Only"] {
            assert!(read(value).is_err(), "{value}");
        }
    }

    #[test]
    fn engines_prefer_cli_then_environment_then_defaults_in_canonical_order() {
        for (option, configured, expected) in [
            (None, None, vec!["pieria", "moirai"]),
            (None, Some("moirai"), vec!["moirai"]),
            (None, Some("none"), vec![]),
            (Some("pieria"), Some("none"), vec!["pieria"]),
            (Some("none"), Some("invalid"), vec![]),
            (Some("moirai,pieria"), None, vec!["pieria", "moirai"]),
            (None, Some("clotho"), vec!["clotho"]),
            (None, Some("cradle"), vec!["clotho"]),
            (Some("cradle,pieria"), None, vec!["pieria", "clotho"]),
            (Some("clotho,lachesis"), None, vec!["pieria", "clotho"]),
            (Some("atropos,pieria"), None, vec!["pieria", "moirai"]),
        ] {
            let result = engines_from(option, configured.map(std::ffi::OsStr::new));
            assert_eq!(result.unwrap(), expected);
        }
    }

    #[test]
    fn invalid_engine_configuration_never_falls_back_to_defaults() {
        for list in [
            "",
            "unknown",
            "pieria,",
            "moirai,moirai",
            "moirai,atropos",
            "none,pieria",
            "moirai,none",
        ] {
            assert!(engines_from(None, Some(list.as_ref())).is_err());
        }
    }

    #[test]
    fn home_prefers_override_then_uses_home_directory() {
        let path = home_from(|name| {
            assert_eq!(name, "PSYCHE_HOME");
            Some("override".into())
        });
        assert_eq!(path, Ok(PathBuf::from("override")));
        for unset in [None, Some(OsString::new())] {
            let path = home_from(|name| match name {
                "PSYCHE_HOME" => unset.clone(),
                "HOME" => Some("parent".into()),
                _ => panic!("unexpected lookup: {name}"),
            });
            assert_eq!(path, Ok(PathBuf::from("parent").join(".psyche")));
            let missing = home_from(|name| match name {
                "PSYCHE_HOME" | "HOME" => unset.clone(),
                _ => panic!("unexpected lookup: {name}"),
            });
            assert_eq!(missing, Err("set PSYCHE_HOME or HOME"));
        }
    }

    fn endpoint() -> String {
        format!("{}://{}.invalid", "https", "endpoint-marker")
    }

    fn synthetic(name: &str) -> Option<String> {
        match name {
            "PSYCHE_MODEL" => Some("synthetic-model".into()),
            "PSYCHE_FORMAT" => Some("anthropic-messages".into()),
            "ICARUS_BASE_URL" => Some(endpoint()),
            "ICARUS_API_KEY" => Some("key-marker".into()),
            "PSYCHE_GATEWAY" => None,
            _ => panic!("unexpected lookup: {name}"),
        }
    }

    #[test]
    fn parses_both_formats_and_preserves_values() {
        for (input, expected) in [
            ("anthropic-messages", Format::Messages),
            ("openai-responses", Format::Responses),
        ] {
            let config = model_from(|name| match name {
                "PSYCHE_FORMAT" => Some(input.into()),
                _ => synthetic(name),
            })
            .unwrap();
            assert_eq!(config.format, expected);
            assert_eq!(config.format.name(), input);
            assert_eq!(config.model, "synthetic-model");
            let gateway = config.gateway.unwrap();
            assert!(gateway.base_url == endpoint());
            assert!(gateway.api_key == "key-marker");
        }
    }

    #[test]
    fn both_formats_strip_only_the_final_version_segment() {
        for format in ["anthropic-messages", "openai-responses"] {
            for prefix in ["", "/proxy/team", "/v1/team", "/v10"] {
                let root = format!("{}{prefix}", endpoint());
                for suffix in ["", "/", "///", "/v1", "/v1/", "/v1///"] {
                    let config = model_from(|name| match name {
                        "PSYCHE_FORMAT" => Some(format.into()),
                        "ICARUS_BASE_URL" => Some(format!("{root}{suffix}")),
                        _ => synthetic(name),
                    })
                    .unwrap();
                    assert!(config.gateway.unwrap().base_url == root);
                }
            }
        }
    }

    #[test]
    fn rejects_an_empty_normalized_root() {
        for url in ["///", "/v1/"] {
            let result = model_from(|name| match name {
                "ICARUS_BASE_URL" => Some(url.into()),
                _ => synthetic(name),
            });
            assert_eq!(result.err(), Some("missing or invalid ICARUS_BASE_URL"));
        }
    }

    #[test]
    fn a_subscription_needs_no_gateway_address_or_key() {
        let config = model_from(|name| match name {
            "PSYCHE_GATEWAY" => Some("claude-subscription".into()),
            "ICARUS_BASE_URL" | "ICARUS_API_KEY" => None,
            _ => synthetic(name),
        });
        assert!(config.unwrap().gateway.is_none());
    }

    #[test]
    fn only_an_unset_riya_key_falls_back_to_the_account_in_the_keychain() {
        let config = |gateway: &str, key: Option<&str>, account: Option<&str>| {
            model_from(|name| match name {
                "PSYCHE_GATEWAY" => Some(gateway.into()),
                "ICARUS_API_KEY" => key.map(Into::into),
                "RIYA_ACCOUNT" => account.map(Into::into),
                _ => synthetic(name),
            })
            .map(|config| config.gateway.unwrap().api_key)
        };
        let research = Some("research");
        for name in ["RIYA", "riya"] {
            let key = config(name, None, research);
            assert_eq!(key.unwrap(), "RIYA_KEYCHAIN:psyche/research");
        }
        let chosen = Some("RIYA_FILE:/private");
        assert_eq!(
            config("RIYA", chosen, research).unwrap(),
            "RIYA_FILE:/private"
        );
        for (gateway, key, account) in [
            ("external", None, research),
            ("RIYA", Some(""), research),
            ("RIYA", None, None),
            ("RIYA", None, Some("-x")),
        ] {
            let error = config(gateway, key, account).unwrap_err();
            assert!(error.contains("ICARUS_API_KEY"), "{error}");
        }
    }

    #[test]
    fn unrelated_names_cannot_supply_either_missing_value() {
        for missing in ["ICARUS_BASE_URL", "ICARUS_API_KEY"] {
            let result = model_from(|name| match name {
                "OTHER_BASE_URL" => Some(endpoint()),
                "OTHER_API_KEY" => Some("key-marker".into()),
                _ if name == missing => None,
                _ => synthetic(name),
            });
            assert!(result.err().unwrap().contains(missing));
        }
    }

    #[test]
    fn default_formats_match_the_two_live_routes() {
        for (name, expected) in [("opus", Format::Messages), ("astra", Format::Responses)] {
            let selected = model_from(|field| match field {
                "PSYCHE_MODEL" => Some(name.into()),
                "PSYCHE_FORMAT" => None,
                _ => synthetic(field),
            })
            .unwrap();
            assert_eq!(selected.format, expected);
        }
    }

    #[test]
    fn errors_identify_the_variable_without_echoing_values() {
        for field in [
            "PSYCHE_MODEL",
            "PSYCHE_FORMAT",
            "ICARUS_BASE_URL",
            "ICARUS_API_KEY",
        ] {
            for invalid in [None, Some(""), Some("  "), Some("marker\n")] {
                let error = model_from(|name| {
                    if name == field {
                        invalid.map(String::from)
                    } else {
                        synthetic(name)
                    }
                })
                .err()
                .unwrap();
                assert!(error.contains(field));
                assert!(!error.contains("marker"));
            }
        }
        let error = model_from(|name| match name {
            "PSYCHE_FORMAT" => Some("unknown-marker".into()),
            _ => synthetic(name),
        })
        .err()
        .unwrap();
        assert!(error.contains("PSYCHE_FORMAT"));
        assert!(!error.contains("marker"));
    }
}
