// SPDX-License-Identifier: AGPL-3.0-only
//! What a parent asks of one worker. A spec only narrows the parent's grant.
//! It never names authority the parent does not already hold.
use super::script::CODE_TOOL;
use psys_outlets::model::{Answering, Diagnostic, Model};
use psys_types::{
    Cancel, ChildGrant, ChildRoute, Format, Json, Kind, ModelError, Opening, Request, Tool, Wire,
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Component, Path},
    sync::Arc,
};

pub(crate) const NAME: &str = "delegate";
const MAX_LABEL: usize = 48;
/// Characters in the name of a child. A host may look up its own work by it, such
/// as a step of a goal.
pub const MAX_CHILD_NAME: usize = 200;

/// The arguments of the `delegate` tool. A host can write the same JSON.
/// An omitted restriction inherits the grant. An explicit null is invalid.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerSpec {
    pub name: String,
    pub task: String,
    /// The part the worker plays, such as `reviewer`. It grants nothing.
    #[serde(
        default,
        deserialize_with = "specified",
        skip_serializing_if = "Option::is_none"
    )]
    pub role: Option<String>,
    /// Relative to the parent's folder.
    #[serde(
        default,
        deserialize_with = "specified",
        skip_serializing_if = "Option::is_none"
    )]
    pub folder: Option<String>,
    #[serde(
        default,
        deserialize_with = "specified",
        skip_serializing_if = "Option::is_none"
    )]
    pub mode: Option<WorkerMode>,
    /// Exactly these tools. Every one must be available to the worker.
    #[serde(
        default,
        deserialize_with = "specified",
        skip_serializing_if = "Option::is_none"
    )]
    pub tools: Option<Vec<String>>,
    /// Hints. The host decides, and the parent's own setting is the fallback.
    #[serde(
        default,
        deserialize_with = "specified",
        skip_serializing_if = "Option::is_none"
    )]
    pub model: Option<String>,
    #[serde(
        default,
        deserialize_with = "specified",
        skip_serializing_if = "Option::is_none"
    )]
    pub effort: Option<String>,
    /// A kit the host offers in `Parts::kit_workers`. Any other is refused.
    #[serde(
        default,
        deserialize_with = "specified",
        skip_serializing_if = "Option::is_none"
    )]
    pub kit: Option<String>,
    /// Continue this earlier child of the same conversation, by its session or
    /// its name. It keeps its history, folder, tools and model.
    #[serde(
        default,
        deserialize_with = "specified",
        skip_serializing_if = "Option::is_none"
    )]
    pub resume: Option<String>,
    /// The parent works on while the child does. Otherwise it waits.
    #[serde(
        default,
        deserialize_with = "specified",
        skip_serializing_if = "Option::is_none"
    )]
    pub background: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerMode {
    /// Only tools the host classifies as reads.
    ReadOnly,
    /// Everything the worker may use. Refused unless that includes a change.
    Edit,
}

/// The model settings a host chose for one worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerModel {
    pub format: Format,
    pub model: String,
    pub effort: String,
    pub thinking: Option<Json>,
    /// The host's name for another connection, which `Parts::child_connection`
    /// opens. `None` uses the parent's.
    pub connection: Option<String>,
}

/// Resolve the hints of a spec against the parent's current opening. A reason
/// keeps the parent's settings, so an unknown name never fails the work. The
/// parent then reads that reason beside the result.
pub type ChildModel =
    dyn Fn(&Opening, &WorkerSpec) -> Result<WorkerModel, &'static str> + Send + Sync;

/// A connection of its own for a child.
#[derive(Clone)]
pub struct ChildConnection {
    pub model: Arc<dyn Model>,
    /// Total context tokens of the child's model there, if known.
    pub window: Option<u64>,
}

/// Open the connection that a recorded route names, also after a restart. A
/// reason says why the child cannot use it now. It never moves to another one.
pub type ChildConnections =
    dyn Fn(&ChildRoute) -> Result<ChildConnection, &'static str> + Send + Sync;

/// Stands in for a connection that is gone, so the child ends with the reason.
pub(crate) struct Gone(pub &'static str);

impl Model for Gone {
    fn wire(&self, _: &Request) -> Result<Wire, ModelError> {
        Err(ModelError::Fatal(self.0.into()))
    }

    fn diagnostic(&self, _: &ModelError) -> Option<Diagnostic> {
        Some(Diagnostic {
            text: self.0,
            resumes: None,
        })
    }

    fn send<'a>(
        &'a self,
        _: &'a Wire,
        _: &'a Cancel,
    ) -> psys_outlets::BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async { Err(ModelError::Fatal(self.0.into())) })
    }
}

fn specified<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn label(text: &str) -> bool {
    !text.trim().is_empty() && text.chars().count() <= MAX_LABEL && !text.contains(char::is_control)
}

impl WorkerSpec {
    pub fn new(name: impl Into<String>, task: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            task: task.into(),
            role: None,
            folder: None,
            mode: None,
            tools: None,
            model: None,
            effort: None,
            kit: None,
            resume: None,
            background: None,
        }
    }

    pub fn parse(args: &str) -> Option<Self> {
        let spec: Self = serde_json::from_str(args).ok()?;
        let hint = |text: &Option<String>| text.as_ref().is_none_or(|t| !t.trim().is_empty());
        (!spec.name.trim().is_empty()
            && spec.name.chars().count() <= MAX_CHILD_NAME
            && !spec.task.trim().is_empty()
            && spec.role.as_deref().is_none_or(label)
            // The host's own list decides which names exist.
            && hint(&spec.kit)
            && hint(&spec.resume)
            && hint(&spec.model)
            && hint(&spec.effort))
        .then_some(spec)
    }

    /// The tool arguments that `parse` reads back.
    pub fn args(&self) -> String {
        serde_json::to_string(self).expect("a spec holds only strings")
    }

    /// The worker's first message. A worker in a deeper folder learns where it
    /// is, since the task often names files as the parent sees them.
    pub fn prompt(&self) -> String {
        self.preface() + &self.task
    }

    /// What the worker learns before its task or the host's brief.
    pub(crate) fn preface(&self) -> String {
        let mut text = String::new();
        if let Some(role) = &self.role {
            text.push_str(&format!("Your role: {}\n\n", role.trim()));
        }
        if let Some(folder) = self.folder.as_deref().filter(|f| *f != ".") {
            text.push_str(&format!(
                "You are already inside the project's {folder:?} folder. Paths start there.\n\n"
            ));
        }
        text
    }

    /// Whether the call asks for a restriction of its own.
    pub(crate) fn narrows(&self) -> bool {
        self.folder.is_some() || self.mode.is_some() || self.tools.is_some() || self.kit.is_some()
    }

    /// Narrow the parent's grant, or refuse. `classify` must be the host's own
    /// judgment of each tool, never the worker's.
    pub fn grant(
        &self,
        parent: &ChildGrant,
        tools: &[Tool],
        turns: u64,
        eligible: impl Fn(&str) -> bool,
        classify: impl Fn(&str) -> Kind,
    ) -> Option<ChildGrant> {
        let root = Path::new(&parent.folder);
        let relative = Path::new(self.folder.as_deref().unwrap_or("."));
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|p| !matches!(p, Component::Normal(_) | Component::CurDir))
            || root.canonicalize().ok()?.as_os_str() != root.as_os_str()
        {
            return None;
        }
        let folder = root.join(relative).canonicalize().ok()?;
        if !folder.is_dir() || !folder.starts_with(root) {
            return None;
        }
        let mut grant = parent.clone();
        grant.folder = folder.to_str()?.into();
        grant.tools.retain(|t| {
            t != NAME && t != CODE_TOOL && tools.iter().any(|tool| tool.name == *t) && eligible(t)
        });
        if self.mode == Some(WorkerMode::ReadOnly) {
            grant.tools.retain(|t| classify(t) == Kind::Read);
        }
        if let Some(requested) = &self.tools {
            grant.tools.retain(|t| requested.contains(t));
            if grant.tools.len() != requested.len()
                || requested.iter().any(|t| !grant.tools.contains(t))
            {
                return None;
            }
        }
        if self.mode == Some(WorkerMode::Edit)
            && !grant.tools.iter().any(|t| classify(t) == Kind::Outward)
        {
            return None;
        }
        // Without a limit there is nothing to take from it.
        if parent.limits.effective().turns != u64::MAX {
            grant.limits.turns = parent.limits.turns.checked_sub(turns)?;
        }
        (grant.limits.turns > 0 && grant.limits.ms > 0 && grant.is_subset_of(parent))
            .then_some(grant)
    }
}

/// Include this definition in both the opening catalog and the root grant.
pub fn delegate_tool() -> Tool {
    let label =
        |about: &str| serde_json::json!({"type":"string","minLength":1,"description":about});
    Tool {
        name: NAME.into(),
        about: "Give a named child a task, such as a search, an isolated fix or a review, and get its summary back. Optionally restrict its relative folder and tools. It cannot delegate or ask for approval. To follow up with a child that has finished, pass its session as resume. It remembers its earlier work.".into(),
        schema: Json(serde_json::json!({
            "type":"object", "additionalProperties":false, "required":["name","task"],
            "properties":{
                "name":{"type":"string","minLength":1,"maxLength":MAX_CHILD_NAME},
                "task":{"type":"string","minLength":1},
                "role":{"type":"string","minLength":1,"maxLength":MAX_LABEL,"description":"The part the child plays, such as reviewer."},
                "folder":{"type":"string","minLength":1},
                "mode":{"type":"string","enum":["read_only","edit"],"description":"read_only leaves only tools that change nothing. Omit to inherit."},
                "tools":{"type":"array","items":{"type":"string","minLength":1},"uniqueItems":true},
                "model":label("A model that suits this work. The result says if it fell back to yours."),
                "effort":label("Thinking effort, such as low or high. Omit to keep yours."),
                "resume":label("The session or name of a finished child of this conversation. It continues with its own history, folder, tools and model. The task is the next message to it."),
                "background":{"type":"boolean","description":"Keep working meanwhile. The result arrives as a message."}
            }
        }).to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classify(name: &str) -> Kind {
        match name {
            "read" => Kind::Read,
            NAME => Kind::Child,
            _ => Kind::Outward,
        }
    }

    #[test]
    fn only_omitted_restrictions_inherit_authority() {
        for args in [
            r#"{"name":"east","task":"inspect","tools":null}"#,
            r#"{"name":"east","task":"inspect","folder":null}"#,
            r#"{"name":"east","task":"inspect","mode":null}"#,
            r#"{"name":"east","task":"inspect","mode":"full"}"#,
            r#"{"name":"east","task":"inspect","role":"a\nb"}"#,
            r#"{"name":"east","task":"inspect","model":" "}"#,
            r#"{"name":"east","task":"inspect","resume":" "}"#,
            r#"{"name":"east","task":"inspect","background":null}"#,
            r#"{"name":"east","task":"inspect","turns":50}"#,
            r#"{"name":"east","task":" "}"#,
        ] {
            assert!(WorkerSpec::parse(args).is_none(), "{args}");
        }
        let mut spec = WorkerSpec::new("east", "inspect");
        assert_eq!(spec.args(), r#"{"name":"east","task":"inspect"}"#);
        assert_eq!(spec.prompt(), "inspect");
        spec.role = Some("reviewer".into());
        spec.mode = Some(WorkerMode::ReadOnly);
        assert_eq!(WorkerSpec::parse(&spec.args()), Some(spec.clone()));
        assert_eq!(spec.prompt(), "Your role: reviewer\n\ninspect");
        spec.folder = Some(".".into());
        assert_eq!(spec.prompt(), "Your role: reviewer\n\ninspect");
        spec.folder = Some("a/b\n".into());
        assert_eq!(
            spec.prompt(),
            "Your role: reviewer\n\nYou are already inside the project's \"a/b\\n\" folder. Paths start there.\n\ninspect"
        );
    }

    #[test]
    fn child_can_only_spend_remaining_turns_and_use_available_tools_inside_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("root");
        std::fs::create_dir_all(root.join("east")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path(), root.join("out")).unwrap();
        let mut parent = ChildGrant {
            folder: root.to_str().unwrap().into(),
            tools: [NAME, "read", "write", "unavailable"]
                .map(Into::into)
                .to_vec(),
            limits: psys_types::Limits {
                turns: 4,
                retries: 2,
                deaths: 1,
                all_deaths: 2,
                ms: 70,
            },
        };
        let tool = |name: &str| Tool {
            name: name.into(),
            about: name.into(),
            schema: Json("{}".into()),
        };
        let tools = [delegate_tool(), tool("read"), tool("write")];
        let mut spec =
            WorkerSpec::parse(r#"{"name":"east","task":"inspect","folder":"east"}"#).unwrap();
        let grant = |spec: &WorkerSpec, parent: &ChildGrant, turns| {
            spec.grant(parent, &tools, turns, |_| true, classify)
        };
        let child = grant(&spec, &parent, 3).unwrap();
        assert_eq!(child.tools, ["read", "write"]);
        assert_eq!(child.limits.turns, 1);
        assert_eq!(child.limits.ms, 70);
        assert!(grant(&spec, &parent, 4).is_none());
        assert!(
            spec.grant(&parent, &tools, 1, |_| false, classify)
                .unwrap()
                .tools
                .is_empty()
        );

        spec.mode = Some(WorkerMode::Edit);
        assert_eq!(grant(&spec, &parent, 1).unwrap().tools, ["read", "write"]);
        spec.mode = Some(WorkerMode::ReadOnly);
        assert_eq!(grant(&spec, &parent, 1).unwrap().tools, ["read"]);
        // A contradiction is refused. Neither restriction silently wins.
        spec.tools = Some(vec!["write".into()]);
        assert!(grant(&spec, &parent, 1).is_none());
        spec.mode = Some(WorkerMode::Edit);
        spec.tools = Some(vec!["read".into()]);
        assert!(grant(&spec, &parent, 1).is_none());
        // An editor cannot come from a parent that only reads.
        spec.tools = None;
        parent.tools.retain(|t| t != "write");
        assert!(grant(&spec, &parent, 1).is_none());
        spec.mode = None;

        for tool in [NAME, "unavailable", "write"] {
            spec.tools = Some(vec![tool.into()]);
            assert!(grant(&spec, &parent, 1).is_none());
        }
        spec.tools = Some(vec![]);
        for path in ["..", "east/..", "/", "out", "missing"] {
            spec.folder = Some(path.into());
            assert!(grant(&spec, &parent, 1).is_none());
        }
    }
}
