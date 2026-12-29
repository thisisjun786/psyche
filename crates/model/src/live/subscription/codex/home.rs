// SPDX-License-Identifier: AGPL-3.0-only
//! A private Codex home for one client. It holds nothing of the person's own
//! setup except a link to the sign-in.
use super::super::{CLIENT, fatal, process};
use crate::live::failure::later;
use psyche_types::ModelError;
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
};

/// Larger than any model accepts, so the client never decides that a
/// conversation is long. The provider refuses a request that is.
const ENDLESS: u64 = 1_000_000_000_000;

/// Unknown names are ignored in this file but stop the client on its command
/// line, so every guard lives here.
const CONFIG: &str = r#"cli_auth_credentials_store = "file"
model_catalog_json = "models.json"
model_context_window = 1000000000000
model_auto_compact_token_limit = 1000000000000
tool_output_token_limit = 1000000000
web_search = "disabled"
project_doc_max_bytes = 0
include_permissions_instructions = false
include_apps_instructions = false
include_collaboration_mode_instructions = false
include_environment_context = false
check_for_update_on_startup = false

[agents]
enabled = false

[analytics]
enabled = false

[history]
persistence = "none"

[skills]
include_instructions = false
bundled.enabled = false

[tools.experimental_request_user_input]
enabled = false

[features]
"#;

/// Features that offer the model something Psyche does not manage, add to the
/// conversation, or keep asking the provider without end.
const DISABLED: &[&str] = &[
    "apply_patch_freeform",
    "apps",
    "browser_use",
    "code_mode",
    "code_mode_host",
    "computer_use",
    "current_time_reminder",
    "fast_mode",
    "goals",
    "hooks",
    "image_generation",
    "in_app_browser",
    "js_repl",
    "memories",
    "multi_agent",
    "multi_agent_v2",
    "plugins",
    "request_permissions_tool",
    "search_tool",
    "shell_tool",
    "skill_mcp_dependency_install",
    "sleep_tool",
    "standalone_web_search",
    "token_budget",
    "tool_suggest",
    "unbounded_connection_retries",
    "unified_exec",
    "view_image",
];

/// The client's own folder for this sign-in.
pub(super) fn source(directory: Option<&Path>) -> Option<PathBuf> {
    directory
        .map(Path::to_owned)
        .or_else(|| process::home().map(|home| home.join(".codex")))
}

/// A link, never a copy: refresh tokens work once, so a refreshed copy would
/// sign the person's own client out. The official client writes in place.
fn link(login: &Path, home: &Path) -> io::Result<()> {
    let link = home.join("auth.json");
    #[cfg(unix)]
    return std::os::unix::fs::symlink(login, link);
    // Symbolic links need a privilege on Windows.
    #[cfg(not(unix))]
    return std::fs::hard_link(login, link);
}

/// Prepare `folder/home`. `None` means that nobody signed in here.
pub(super) fn prepare(
    folder: &Path,
    directory: Option<&Path>,
    catalog: &Value,
) -> Result<Option<PathBuf>, ModelError> {
    let login = source(directory).map(|source| source.join("auth.json"));
    let Some(login) = login.filter(|file| file.is_file()) else {
        return Ok(None);
    };
    let home = folder.join("home");
    let models = home.join("models.json");
    let config = CONFIG.replace("\"models.json\"", &Value::from(models.to_str()).to_string());
    let disabled = DISABLED.iter().map(|name| format!("{name} = false\n"));
    let config: String = std::iter::once(config).chain(disabled).collect();
    std::fs::create_dir(&home)
        .and_then(|()| std::fs::write(&models, catalog.to_string()))
        .and_then(|()| std::fs::write(home.join("config.toml"), config))
        .and_then(|()| link(&login, &home))
        .map_err(|_| later())?;
    Ok(Some(home))
}

/// The one model of this conversation, described as a plain model. The bundled
/// descriptions add tools, sub-agents, a paid speed tier and a length at which
/// the client shortens the conversation itself. No setting removes them all.
pub(super) fn catalog(bundled: &Value, model: &str) -> Result<Value, ModelError> {
    let models = bundled["models"].as_array().ok_or_else(|| fatal(CLIENT))?;
    // A model newer than the client still needs a description, or the client
    // falls back to one with its own limits.
    let known = models.iter().find(|entry| entry["slug"] == model);
    let known = known.or(models.first()).and_then(Value::as_object);
    let mut entry = known.ok_or_else(|| fatal(CLIENT))?.clone();
    for name in [
        "apply_patch_tool_type",
        "default_service_tier",
        "multi_agent_reasoning_effort",
        "multi_agent_version",
        "tool_mode",
        "upgrade",
    ] {
        entry.remove(name);
    }
    if let Some(messages) = entry
        .get_mut("model_messages")
        .and_then(Value::as_object_mut)
    {
        messages.remove("multi_agent");
    }
    for (name, value) in [
        ("slug", json!(model)),
        ("additional_speed_tiers", json!([])),
        ("auto_compact_token_limit", json!(ENDLESS)),
        ("context_window", json!(ENDLESS)),
        ("experimental_supported_tools", json!([])),
        ("max_context_window", json!(ENDLESS)),
        ("service_tiers", json!([])),
        ("support_verbosity", json!(false)),
        ("supports_search_tool", json!(false)),
        ("use_responses_lite", json!(false)),
    ] {
        entry.insert(name.into(), value);
    }
    Ok(json!({"models": [entry]}))
}
