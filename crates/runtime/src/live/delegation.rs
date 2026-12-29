// SPDX-License-Identifier: AGPL-3.0-only
use super::driver::Driver;
use super::*;
use crate::children::Children;
use psyche_loop::Event as Input;
use psyche_types::{Call, ChildGrant, ChildStarted, Entry, Item, Tool};
use serde::Deserialize;
use std::path::{Component, Path};

pub(super) const NAME: &str = "delegate";

/// The host binds this adapter to the supplied child, never to the parent.
pub type ChildHands =
    dyn Fn(&SessionKey, &ChildGrant) -> Result<Arc<dyn Tools>, Error> + Send + Sync;

/// What the product wants to have back when this child ends. The parent's key and the approved call come in.
pub type ChildCarry = dyn Fn(&SessionKey, &Call) -> Option<Json> + Send + Sync;

/// Include this definition in both the opening catalog and the root grant.
pub fn delegate_tool() -> Tool {
    Tool {
        name: NAME.into(),
        about: "Give a named child a task. Optionally restrict its relative folder and tools. It cannot delegate or ask for approval.".into(),
        schema: Json(serde_json::json!({
            "type":"object", "additionalProperties":false, "required":["name","task"],
            "properties":{
                "name":{"type":"string","minLength":1,"maxLength":48},
                "task":{"type":"string","minLength":1},
                "folder":{"type":"string","minLength":1},
                "tools":{"type":"array","items":{"type":"string","minLength":1},"uniqueItems":true}
            }
        }).to_string()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Task {
    pub(super) name: String,
    pub(super) task: String,
    #[serde(default, deserialize_with = "specified")]
    folder: Option<String>,
    #[serde(default, deserialize_with = "specified")]
    tools: Option<Vec<String>>,
}

// An omitted restriction inherits the grant. An explicit null is invalid.
fn specified<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

impl Task {
    pub(super) fn parse(args: &str) -> Option<Self> {
        let task: Self = serde_json::from_str(args).ok()?;
        if task.name.trim().is_empty()
            || task.name.chars().count() > 48
            || task.task.trim().is_empty()
        {
            return None;
        }
        Some(task)
    }

    pub(super) fn key(&self, parent: &SessionKey) -> Result<SessionKey, Error> {
        use std::io::Read;
        let mut nonce = [0; 16];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut nonce))
            .map_err(|_| Error::Invalid("cannot allocate child identity"))?;
        let label: String = self
            .name
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect();
        Ok(SessionKey {
            owner: parent.owner.clone(),
            name: format!("child-{label}-{:032x}", u128::from_be_bytes(nonce)),
        })
    }

    fn grant(
        &self,
        parent: &ChildGrant,
        tools: &[Tool],
        turns: u64,
        eligible: impl Fn(&str) -> bool,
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
        grant
            .tools
            .retain(|t| t != NAME && tools.iter().any(|tool| tool.name == *t) && eligible(t));
        if let Some(requested) = &self.tools {
            grant.tools.retain(|t| requested.contains(t));
            if grant.tools.len() != requested.len()
                || requested.iter().any(|t| !grant.tools.contains(t))
            {
                return None;
            }
        }
        grant.limits.turns = parent.limits.turns.checked_sub(turns)?;
        (grant.limits.turns > 0 && grant.limits.ms > 0 && grant.is_subset_of(parent))
            .then_some(grant)
    }
}

pub(super) fn settings(items: &[Item]) -> Result<&Opening, Error> {
    match items.first().map(|i| &i.event) {
        Some(Entry::Opened(o)) => Ok(o),
        _ => Err(Error::Invalid("missing opening")),
    }
}

impl Driver {
    pub(super) async fn refuse_question(&mut self, act: Act) -> Result<(), Error> {
        let id = self
            .session
            .items()?
            .iter()
            .rev()
            .find_map(|item| match &item.event {
                Entry::Question { id, call, .. }
                    if item.run == self.session.run() && call.act == act =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .ok_or(Error::Invalid("missing child question"))?;
        self.decide(id, Decision::No).await?;
        Ok(())
    }

    pub(super) fn child_grant(&self, call: &Call, opening: &Opening) -> Option<ChildGrant> {
        // A pending approval cannot authorize a different task after erasure.
        if opening.parent.is_some()
            || call.tool != NAME
            || call.act.kind != Kind::Child
            || call.args.contains(psyche_record::WITHDRAWN)
        {
            return None;
        }
        let worker = self.app.parts.worker.as_ref();
        Task::parse(&call.args)?
            .grant(&opening.grant, &opening.tools, self.run.turns, |name| {
                self.app.parts.child_hands.is_some()
                    && (self.app.parts.child_tools)(name)
                    && worker.is_none_or(|w| w.permits(name))
                    && self
                        .app
                        .parts
                        .external_tool
                        .as_ref()
                        .is_none_or(|tool| tool == name)
            })
            .filter(|grant| worker.is_none_or(|w| w.compatible(grant)))
    }

    pub(super) fn children_book(&self, items: &[Item]) -> Result<Children, Error> {
        Children::replay(self.session.key(), self.session.run(), items)
            .map_err(|_| Error::Invalid("invalid child history"))
    }

    pub(super) async fn authorize_child(
        &mut self,
        allowed: psyche_permission::Allowed,
        grant: ChildGrant,
        carry: Option<Json>,
    ) -> Result<(), Error> {
        let act = allowed.call().act;
        let (call_id, call) = self.call(act)?;
        let task = Task::parse(&call.args).ok_or(Error::Invalid("missing child task"))?;
        let start = ChildStarted {
            call_id,
            child: task.key(self.session.key())?,
            grant,
            carry,
        };
        let mut book = self.children_book(self.session.items()?)?;
        match self.session.begin(vec![allowed]).await {
            Ok(_) => {}
            // A crash after begin but before the batch below leaves the
            // same proposal under judgment. Policy has just allowed it again.
            Err(psyche_record::Refused::Duplicate)
                if self
                    .session
                    .proposed(self.session.run(), act.id)
                    .is_some_and(|seq| seq <= self.opened)
                    && !book.pending().any(|c| c.call_id == start.call_id) => {}
            Err(psyche_record::Refused::Store(e)) => return Err(e.into()),
            Err(_) => return Err(Error::Invalid("child authorization rejected")),
        }
        // The queued Spawn cannot run until both the start and reducer input
        // have synced. Verify the actual receipt against the pre-write book.
        self.transition(
            Input::Allowed {
                id: act.id,
                rev: act.rev,
            },
            vec![Entry::ChildStarted(start.clone())],
        )
        .await?;
        let items = self.session.items()?;
        book.start(start, |entry| {
            items
                .iter()
                .rev()
                .find(|i| i.event == entry)
                .cloned()
                .ok_or_else(|| std::io::Error::other("missing child start"))
        })
        .map_err(|_| Error::Invalid("invalid child start"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_omitted_restrictions_inherit_authority() {
        for args in [
            r#"{"name":"east","task":"inspect","tools":null}"#,
            r#"{"name":"east","task":"inspect","folder":null}"#,
            r#"{"name":"east","task":"inspect","turns":50}"#,
            r#"{"name":"east","task":" "}"#,
        ] {
            assert!(Task::parse(args).is_none());
        }
    }

    #[test]
    fn child_can_only_spend_remaining_turns_and_use_available_tools_inside_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("root");
        std::fs::create_dir_all(root.join("east")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path(), root.join("out")).unwrap();
        let parent = ChildGrant {
            folder: root.to_str().unwrap().into(),
            tools: vec!["delegate".into(), "read".into(), "unavailable".into()],
            limits: psyche_types::Limits {
                turns: 4,
                retries: 2,
                deaths: 1,
                all_deaths: 2,
                ms: 70,
            },
        };
        let tools = [
            delegate_tool(),
            Tool {
                name: "read".into(),
                about: "Read".into(),
                schema: Json("{}".into()),
            },
        ];
        let mut task = Task::parse(r#"{"name":"east","task":"inspect","folder":"east"}"#).unwrap();
        let child = task.grant(&parent, &tools, 3, |_| true).unwrap();
        assert_eq!(child.tools, ["read"]);
        assert_eq!(child.limits.turns, 1);
        assert_eq!(child.limits.ms, 70);
        assert!(task.grant(&parent, &tools, 4, |_| true).is_none());
        assert!(
            task.grant(&parent, &tools, 1, |_| false)
                .unwrap()
                .tools
                .is_empty()
        );
        for tool in ["delegate", "unavailable", "write"] {
            task.tools = Some(vec![tool.into()]);
            assert!(task.grant(&parent, &tools, 1, |_| true).is_none());
        }
        task.tools = Some(vec![]);
        for path in ["..", "east/..", "/", "out", "missing"] {
            task.folder = Some(path.into());
            assert!(task.grant(&parent, &tools, 1, |_| true).is_none());
        }
    }
}
