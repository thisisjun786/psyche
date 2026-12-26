// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::{env, ffi::OsString, path::PathBuf};

pub use psyche_types::Format;

// Keep the endpoint and key out of debug output.
pub struct ModelConfig {
    pub model: String,
    /// API root without a trailing slash or final `/v1` segment.
    pub base_url: String,
    pub api_key: String,
    pub format: Format,
}

/// Gateway settings are also needed when the model comes from a saved session.
pub struct Gateway {
    pub base_url: String,
    pub api_key: String,
}

pub fn gateway() -> Result<Gateway, &'static str> {
    gateway_from(|name| env::var(name).ok())
}

fn gateway_from(lookup: impl Fn(&str) -> Option<String>) -> Result<Gateway, &'static str> {
    const INVALID_ROOT: &str = "missing or invalid ICARUS_BASE_URL";
    let url = lookup("ICARUS_BASE_URL").ok_or(INVALID_ROOT)?;
    let root = url.trim_end_matches('/');
    let root = root
        .strip_suffix("/v1")
        .unwrap_or(root)
        .trim_end_matches('/');
    if root.trim().is_empty() || url.contains(char::is_control) {
        return Err(INVALID_ROOT);
    }
    let api_key = lookup("ICARUS_API_KEY")
        .filter(|key| !key.trim().is_empty() && !key.contains(char::is_control))
        .ok_or("missing or invalid ICARUS_API_KEY")?;
    Ok(Gateway {
        base_url: root.to_owned(),
        api_key,
    })
}

pub fn home() -> Result<PathBuf, &'static str> {
    home_from(|name| env::var_os(name))
}

fn home_from(lookup: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, &'static str> {
    if let Some(path) = lookup("PSYCHE_HOME").filter(|path| !path.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    lookup("HOME")
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(path).join(".psyche"))
        .ok_or("set PSYCHE_HOME or HOME")
}

pub fn model(selected: Option<&str>) -> Result<ModelConfig, &'static str> {
    model_from(|name| match name {
        "PSYCHE_MODEL" if selected.is_some() => selected.map(str::to_owned),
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
    let Gateway { base_url, api_key } = gateway_from(lookup)?;
    Ok(ModelConfig {
        model,
        format,
        base_url,
        api_key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
            assert!(config.base_url == endpoint());
            assert!(config.api_key == "key-marker");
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
                    assert!(config.base_url == root);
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
