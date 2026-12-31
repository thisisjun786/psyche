// SPDX-License-Identifier: AGPL-3.0-only
//! The external tool servers of a session: the product's and the person's own.
use crate::{cli::Exit, program::Failure};
use psys_contract::{AgentEntry, ToolServer};
use psys_kit::external::{CALL, FIND, Link, Server, shown};
use std::{
    collections::BTreeMap,
    env, fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

/// Names the person's own list in place of `mcp.json` in `PSYCHE_HOME`.
const SETTING: &str = "PSYCHE_MCP_SERVERS";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    servers: BTreeMap<String, ToolServer>,
}

fn wrong(file: &Path, cause: impl std::fmt::Display) -> Failure {
    Failure::new(Exit::Config, format!("{}: {cause}", file.display()))
}

fn own() -> Result<BTreeMap<String, ToolServer>, Failure> {
    let named = env::var_os(SETTING).filter(|path| !path.is_empty());
    let required = named.is_some();
    let file = match named {
        Some(path) => PathBuf::from(path),
        None => match crate::config::home() {
            Ok(home) => home.join("mcp.json"),
            Err(_) => return Ok(BTreeMap::new()),
        },
    };
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound && !required => return Ok(BTreeMap::new()),
        Err(error) => return Err(wrong(&file, error)),
    };
    let File { servers } = serde_json::from_str(&text).map_err(|error| wrong(&file, error))?;
    for (name, server) in &servers {
        if let Some(problem) = server.problem(name) {
            return Err(wrong(&file, format!("mcp server {name:?}: {problem}")));
        }
    }
    Ok(servers)
}

/// The product's servers with the person's own. The person's replaces one of
/// the same name.
pub(crate) fn servers(product: &BTreeMap<String, ToolServer>) -> Result<Vec<Server>, Failure> {
    let mut all = product.clone();
    all.extend(own()?);
    Ok(all.into_iter().filter_map(server).collect())
}

/// `None` only for a server without an address, which the checks above refuse.
fn server((name, declared): (String, ToolServer)) -> Option<Server> {
    let link = match (declared.command, declared.url) {
        (Some(command), _) => Link::Stdio {
            command,
            args: declared.args,
            env: declared.env,
        },
        (None, Some(url)) => Link::Http {
            url,
            token_env: declared.token_env,
        },
        (None, None) => return None,
    };
    let seconds = declared.timeout_seconds.map(u64::from);
    Some(Server {
        about: declared.about,
        eager: declared.eager,
        read_only: declared.read_only,
        timeout: seconds.map_or(Server::TIMEOUT, Duration::from_secs),
        ..Server::new(&name, link)
    })
}

/// Whether an agent may name this tool in its contract. The tools of a declared
/// server are only known once it runs. A person's list that cannot be read is
/// reported when a session starts, so it decides nothing here.
pub(crate) fn known(tool: &str, declared: &BTreeMap<String, ToolServer>) -> bool {
    matches!(tool, FIND | CALL)
        || tool.split_once("__").is_some_and(|(server, _)| {
            declared.contains_key(server) || own().map_or(true, |own| own.contains_key(server))
        })
}

/// Give the tools an agent names the spelling the model sees, which differs for
/// a name that some provider would refuse.
pub(crate) fn spell(agent: &mut AgentEntry) {
    let works = agent.conversation.iter_mut().chain(&mut agent.goal);
    let works = works.flat_map(|work| &mut work.tools);
    let worker = agent.worker.iter_mut().flat_map(|kit| &mut kit.tools);
    let kits = agent.kits.iter_mut().flat_map(|kit| &mut kit.tools);
    for tool in works.chain(worker).chain(kits) {
        *tool = shown(tool);
    }
    if let Some(tools) = &mut agent.tools {
        *tools = tools.iter().map(|tool| shown(tool)).collect();
    }
}
