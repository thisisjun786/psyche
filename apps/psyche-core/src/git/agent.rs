// SPDX-License-Identifier: AGPL-3.0-only
//! The `forge` tool of a conversation.
use super::{Server, failed};
use crate::program::Failure;
use psys_kit::served::Serves;
use psys_outlets::BoxFuture;
use psys_session_journal::tools::Effect;
use psys_storage::forge::{Ask, Caller};
use psys_types::{ActResult, Kind};
use serde::Deserialize;
use serde_json::Value;
use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use tokio::sync::OnceCell;

/// What only makes sense beside a working folder.
#[derive(Debug, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
enum Folder {
    Clone {
        repo: String,
        branch: Option<String>,
        path: PathBuf,
    },
    Push {
        repo: Option<String>,
        branch: Option<String>,
        path: PathBuf,
    },
}

#[derive(Debug)]
enum Request {
    Ask(Ask),
    Folder(Folder),
}

fn parse(args: &str) -> Result<Request, String> {
    let wrong = |error: serde_json::Error| error.to_string();
    let mut args: Value = serde_json::from_str(args).map_err(wrong)?;
    // Some models name every field.
    if let Some(fields) = args.as_object_mut() {
        fields.retain(|_, value| !value.is_null());
    }
    let here = matches!(args["do"].as_str(), Some("clone" | "push"));
    let request = match here {
        true => serde_json::from_value(args).map(Request::Folder),
        false => serde_json::from_value(args).map(Request::Ask),
    };
    request.map_err(wrong)
}

/// Whether a path leads into the folder, also if its end does not exist yet.
fn inside(folder: &Path, path: &Path) -> bool {
    let known = path.ancestors().find_map(|part| {
        let real = part.canonicalize().ok()?;
        Some((real, path.strip_prefix(part).ok()?))
    });
    folder.canonicalize().is_ok_and(|folder| {
        known.is_some_and(|(real, rest)| {
            let plain = |part| matches!(part, Component::Normal(_));
            real.starts_with(folder) && rest.components().all(plain)
        })
    })
}

/// The server for one conversation. It opens with the first call.
pub(crate) struct Desk {
    caller: Caller,
    folder: PathBuf,
    /// Whether working folders can be anywhere, as for the session's other tools.
    anywhere: bool,
    server: Arc<OnceCell<Server>>,
}

impl Desk {
    pub fn new(name: String, folder: PathBuf, anywhere: bool) -> Self {
        Self {
            caller: Caller::member(name),
            folder,
            anywhere,
            server: Arc::default(),
        }
    }

    /// The working folder that a call names.
    fn at(&self, path: &Path) -> Result<PathBuf, String> {
        let path = self.folder.join(path);
        if self.anywhere || inside(&self.folder, &path) {
            return Ok(path);
        }
        Err(format!(
            "{} is outside of the session folder {}. Name a folder in it",
            path.display(),
            self.folder.display()
        ))
    }
}

impl Serves for Desk {
    fn kind(&self, args: &str) -> Kind {
        psys_kit::forge::kind(args)
    }

    fn act(&self, args: &str) -> Result<BoxFuture<'static, ActResult>, String> {
        let mut request = parse(args)?;
        if let Request::Folder(Folder::Clone { path, .. } | Folder::Push { path, .. }) =
            &mut request
        {
            *path = self.at(path)?;
        }
        let caller = self.caller.clone();
        let server = self.server.clone();
        Ok(Box::pin(async move {
            let done = async {
                let server = server.get_or_try_init(Server::open).await?;
                match request {
                    Request::Ask(ask) => server.service.ask(&caller, ask).await,
                    Request::Folder(Folder::Clone { repo, branch, path }) => {
                        server.clone(&repo, branch.as_deref(), &path).await
                    }
                    Request::Folder(Folder::Push { repo, branch, path }) => {
                        server.push(&caller, &path, repo, branch).await
                    }
                }
                .map_err(failed)
            };
            match done.await {
                Ok(value) => ActResult::Completed(match value {
                    Value::String(text) => text,
                    value => value.to_string(),
                }),
                Err(Failure(_, why)) => ActResult::Failed(why),
            }
        }))
    }

    /// The model looks at the repository itself. Asking again for a merge that
    /// went through returns that merge.
    fn effect<'a>(&'a self, args: &str) -> Option<BoxFuture<'a, Effect>> {
        parse(args).ok()?;
        Some(Box::pin(async { Effect::Unknown }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_kit::forge::{ACTS, LOOKS, tool};
    use serde_json::json;

    #[test]
    fn a_working_folder_is_where_the_session_works() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("session");
        std::fs::create_dir_all(folder.join("old")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path(), folder.join("out")).unwrap();
        let desk = |anywhere| Desk::new("one".into(), folder.clone(), anywhere);
        let whole = folder.join("new").to_str().unwrap().to_owned();
        for path in [".", "new", "old", "old/new", "a/b/c", &whole] {
            assert!(desk(false).at(Path::new(path)).is_ok(), "{path}");
        }
        for path in ["..", "../new", "new/../../x", "out/new", "/new"] {
            assert!(desk(false).at(Path::new(path)).is_err(), "{path}");
            assert!(desk(true).at(Path::new(path)).is_ok(), "{path}");
        }
    }

    #[test]
    fn every_offered_action_is_understood_and_judged_alike() {
        let full = json!({"repo":"app","kind":"code","number":1,"title":"t","body":"b","text":"x",
            "branch":"b","base":"main","closes":[1],"commit":"c","name":"tests","passed":true,
            "detail":"d","approve":true,"note":"n","checks":["tests"],"path":"p","expected":"v",
            "message":"m","at":"main","folder":"f","state":"open","card":"c","after":1,"limit":2,"source":"s"});
        let schema: Value = serde_json::from_str(&tool().schema.0).unwrap();
        for name in full.as_object().unwrap().keys() {
            assert!(schema["properties"][name].is_object(), "{name}");
        }
        for action in LOOKS.into_iter().chain(ACTS) {
            // Leave out what this action does not take, as its error names it.
            let mut args = full.clone();
            args["do"] = json!(action);
            let request = loop {
                match parse(&args.to_string()) {
                    Ok(request) => break request,
                    Err(why) => {
                        let extra = why.strip_prefix("unknown field `");
                        let extra = extra.and_then(|rest| rest.split('`').next());
                        let extra = extra.unwrap_or_else(|| panic!("{action}: {why}"));
                        args.as_object_mut().unwrap().remove(extra).unwrap();
                    }
                }
            };
            let looks = matches!(&request, Request::Ask(ask) if ask.reads());
            assert_eq!(looks, LOOKS.contains(&action), "{action}");
        }
        assert!(parse(r#"{"do":"log","repo":"app","path":null}"#).is_ok());
    }
}
