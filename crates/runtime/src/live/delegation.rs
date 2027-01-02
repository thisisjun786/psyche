// SPDX-License-Identifier: AGPL-3.0-only
use super::driver::Driver;
use super::*;
use crate::children::script::{self, CODE_TOOL};
pub(super) use crate::children::spec::NAME;
use crate::children::{Children, WorkerSpec, receipt};
use psys_loop::Event as Input;
use psys_types::{Call, ChildGrant, ChildHow, ChildRoute, ChildStarted, Entry, Item};

/// The host binds this adapter to the supplied child, never to the parent.
pub type ChildHands =
    dyn Fn(&SessionKey, &ChildGrant) -> Result<Arc<dyn Tools>, Error> + Send + Sync;

/// What the product wants to have back when this child ends. The parent's key and the approved call come in.
pub type ChildCarry = dyn Fn(&SessionKey, &Call) -> Option<Json> + Send + Sync;

/// Words the child's first message from what the host knows of the whole work. The parent's history and the
/// request come in. None passes the task on as it is. An error starts nothing, and the model reads it.
pub type ChildBrief = dyn for<'a> Fn(&'a [Item], &'a WorkerSpec) -> BoxFuture<'a, Result<Option<String>, String>>
    + Send
    + Sync;

/// Whether a call to this tool runs in a session of its own.
pub(super) fn opens_session(tool: &str) -> bool {
    tool == NAME || tool == CODE_TOOL
}

/// What an approved delegation may start.
pub(super) struct Offer {
    pub grant: ChildGrant,
    /// The earlier child that it continues.
    pub resumed: Option<SessionKey>,
    /// The model settings to record, if they are not simply the parent's.
    pub route: Option<ChildRoute>,
    pub brief: Option<String>,
}

/// Why a delegation cannot start.
pub(super) const UNAVAILABLE: &str = "Not available now.";

/// A fresh session of the parent's owner. The name only helps a reader.
pub(super) fn key(name: &str, parent: &SessionKey) -> Result<SessionKey, Error> {
    use std::io::Read;
    let mut nonce = [0; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut nonce))
        .map_err(|_| Error::Invalid("cannot allocate child identity"))?;
    let label = name.chars().filter(char::is_ascii_alphanumeric);
    // The name of the session is also the name of its files.
    let label: String = label.take(48).collect();
    Ok(SessionKey {
        owner: parent.owner.clone(),
        name: format!("child-{label}-{:032x}", u128::from_be_bytes(nonce)),
    })
}

/// What the call asked for and why it did not get it, on one short line.
fn missed(spec: &WorkerSpec, why: &str, model: &str) -> Option<String> {
    const SHOWN: usize = 80;
    let short = |text: &String| {
        let text = text.trim().chars().filter(|c| !c.is_control());
        text.take(SHOWN).collect::<String>()
    };
    let asked = match (&spec.model, &spec.effort) {
        (Some(model), Some(effort)) => format!("'{}' at effort '{}'", short(model), short(effort)),
        (Some(model), None) => format!("'{}'", short(model)),
        (None, Some(effort)) => format!("effort '{}'", short(effort)),
        (None, None) => format!("role '{}'", short(spec.role.as_ref()?)),
    };
    Some(format!(
        "requested {asked} unavailable ({why}); ran on '{model}'"
    ))
}

fn route(opening: &Opening) -> ChildRoute {
    ChildRoute {
        format: opening.format,
        model: opening.model.clone(),
        effort: opening.effort.clone(),
        thinking: opening.thinking.clone(),
        connection: None,
        fallback: None,
    }
}

pub(super) fn settings(items: &[Item]) -> Result<&Opening, Error> {
    match items.first().map(|i| &i.event) {
        Some(Entry::Opened(o)) => Ok(o),
        _ => Err(Error::Invalid("missing opening")),
    }
}

/// Whether this starts a session that can do more than look.
pub(super) fn may_act(call: &Call) -> bool {
    call.act.kind == Kind::Child
        && WorkerSpec::parse(&call.args)
            .is_none_or(|spec| spec.mode != Some(crate::WorkerMode::ReadOnly))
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

    /// What this call may start, or what to tell the model instead.
    pub(super) async fn child_offer(
        &self,
        call: &Call,
        opening: &Opening,
    ) -> Result<Offer, String> {
        if call.tool == CODE_TOOL {
            let grant = self.script_grant(call, opening).ok_or(UNAVAILABLE)?;
            return Ok(Offer {
                grant,
                resumed: None,
                route: None,
                brief: None,
            });
        }
        // A pending approval cannot authorize a different task after erasure.
        if opening.parent.is_some()
            || call.tool != NAME
            || call.act.kind != Kind::Child
            || call.args.contains(psys_session_journal::WITHDRAWN)
        {
            return Err(UNAVAILABLE.into());
        }
        let spec = WorkerSpec::parse(&call.args).ok_or(UNAVAILABLE)?;
        if let Some(who) = &spec.resume {
            return self.continued(&spec, who, opening).await;
        }
        // The host names a request that is too wide. The grant would only say no.
        let brief = self.brief(&spec).await?;
        Ok(Offer {
            grant: self.fresh_grant(&spec, opening).ok_or(UNAVAILABLE)?,
            resumed: None,
            route: self.fresh_route(&spec, opening)?,
            brief,
        })
    }

    /// The host's words for this piece of work, or why it is too wide.
    async fn brief(&self, spec: &WorkerSpec) -> Result<Option<String>, String> {
        match &self.app.parts.child_brief {
            Some(word) => word(self.session.items().map_err(|_| UNAVAILABLE)?, spec).await,
            None => Ok(None),
        }
    }

    /// The host decides whether a hint is configured, signed in and allowed.
    fn fresh_route(
        &self,
        spec: &WorkerSpec,
        opening: &Opening,
    ) -> Result<Option<ChildRoute>, String> {
        let hinted = spec.model.is_some() || spec.effort.is_some() || spec.role.is_some();
        let Some(choose) = &self.app.parts.child_model else {
            return Ok(None);
        };
        if !hinted && spec.kit.is_none() {
            return Ok(None);
        }
        let now = opening::current(opening, self.session.items().map_err(|_| UNAVAILABLE)?);
        Ok(match choose(&now, spec) {
            Ok(chosen) => Some(ChildRoute {
                format: chosen.format,
                model: chosen.model,
                effort: chosen.effort,
                thinking: chosen.thinking,
                connection: chosen.connection,
                fallback: None,
            }),
            Err(why) => missed(spec, why, &now.model).map(|note| ChildRoute {
                fallback: Some(note),
                ..route(&now)
            }),
        })
    }

    pub(super) fn child_connection(
        &self,
        route: &ChildRoute,
    ) -> Result<crate::children::ChildConnection, &'static str> {
        match &self.app.parts.child_connection {
            Some(connect) => connect(route),
            None => Err("The host no longer offers this connection."),
        }
    }

    /// A continued child keeps its model and connection, so that everything it
    /// has read reaches the same provider unchanged.
    fn kept_route(
        &self,
        spec: &WorkerSpec,
        served: &[receipt::Served<'_>],
        opening: &Opening,
    ) -> Result<Option<ChildRoute>, String> {
        let items = self.session.items().map_err(|_| UNAVAILABLE)?;
        let (Some(origin), Some(last)) = (served.first(), served.last()) else {
            return Ok(None);
        };
        let mut kept = match &last.start.route {
            Some(kept) => kept.clone(),
            None => {
                // Older journals did not record what a hint led to.
                let hinted = |spec: &WorkerSpec| {
                    spec.model.is_some() || spec.effort.is_some() || spec.kit.is_some()
                };
                if origin.spec.as_ref().is_none_or(hinted) {
                    return Ok(None);
                }
                let then = items.partition_point(|item| item.seq <= origin.seq);
                route(&opening::current(opening, &items[..then]))
            }
        };
        let same = spec.model.as_ref().is_none_or(|asked| {
            *asked == kept.model
                || kept.connection.as_ref().is_some_and(|name| {
                    let rest = asked.strip_prefix(name.as_str());
                    rest.and_then(|rest| rest.strip_prefix('/')) == Some(kept.model.as_str())
                })
        }) && spec.effort.as_ref().is_none_or(|e| *e == kept.effort);
        kept.fallback = if same {
            None
        } else {
            missed(
                spec,
                "a continued child keeps its model and effort",
                &kept.model,
            )
        };
        Ok(Some(kept))
    }

    fn fresh_grant(&self, spec: &WorkerSpec, opening: &Opening) -> Option<ChildGrant> {
        let worker = match &spec.kit {
            Some(kit) => Some(self.app.parts.kit_workers.get(kit)?),
            None => self.app.parts.worker.as_ref(),
        };
        spec.grant(
            &opening.grant,
            &opening.tools,
            self.run.turns,
            |name| {
                self.app.parts.child_hands.is_some()
                    && (self.app.parts.child_tools)(name)
                    && worker.is_none_or(|w| w.permits(name))
                    && self
                        .app
                        .parts
                        .external_tool
                        .as_ref()
                        .is_none_or(|tool| tool == name)
            },
            self.app.parts.classify,
        )
        // The call can narrow a kit it chose. The product's own worker
        // kit stays whole.
        .filter(|grant| spec.kit.is_some() || worker.is_none_or(|w| w.compatible(grant)))
    }

    /// Only this conversation's own record can name a child to continue, and
    /// only once its last end is certain. It keeps the grant it opened with.
    async fn continued(
        &self,
        spec: &WorkerSpec,
        who: &str,
        opening: &Opening,
    ) -> Result<Offer, String> {
        let refuse = |why: &str| Err(format!("Cannot continue {who:?}. {why}"));
        let served = receipt::find(self.session.items().map_err(|_| UNAVAILABLE)?, who);
        let Some(last) = served.last() else {
            return refuse("This conversation has no such child. Omit resume to start a new one.");
        };
        if self.session.inherited(last.seq) {
            return refuse(
                "It belongs to the conversation this one was copied from. Omit resume to start a new one.",
            );
        }
        match last.how {
            None => return refuse("It is still working. Wait for its result."),
            Some(ChildHow::Unknown) => {
                return refuse(
                    "Its last outcome is unknown and something may still be running. Omit resume to start a new one.",
                );
            }
            Some(_) => {}
        }
        let parts = &self.app.parts;
        let grant = &last.start.grant;
        if parts.external_tool.is_some()
            || !grant.tools.is_empty() && parts.child_hands.is_none()
            || self.run.turns >= opening.grant.limits.effective().turns
        {
            return Err(UNAVAILABLE.into());
        }
        // Never widen or silently ignore a restriction the call asks for. Two
        // kits can hold the same tools, but only one wrote its instructions.
        let opened = served.first().and_then(|call| call.spec.as_ref());
        let other_kit =
            spec.kit.is_some() && spec.kit.as_ref() != opened.and_then(|s| s.kit.as_ref());
        if other_kit
            || spec.narrows()
                && self.fresh_grant(spec, opening).is_none_or(|asked| {
                    let mut tools = [asked.tools, grant.tools.clone()];
                    // A child of an earlier release could not look back.
                    for tools in &mut tools {
                        tools.retain(|tool| tool != psys_types::output::LOOK_BACK);
                        tools.sort();
                    }
                    asked.folder != grant.folder || tools[0] != tools[1]
                })
        {
            return refuse(
                "It keeps the folder, tools and kit it started with. Omit folder, mode, tools and kit, or omit resume to start a new one.",
            );
        }
        let route = self.kept_route(spec, &served, opening)?;
        if let Some(route) = &route
            && let Some(name) = &route.connection
            && let Err(why) = self.child_connection(route)
        {
            return refuse(&format!(
                "Its model connection {name} is unavailable ({why}). Omit resume to start a new one."
            ));
        }
        // The work can belong to another step by now. The host checks it as it
        // would for a fresh child with what this one keeps.
        // The grant tells this even after the first call was withdrawn.
        let mut kept = spec.clone();
        kept.kit = kept
            .kit
            .or_else(|| opened.and_then(|first| first.kit.clone()));
        if kept.folder.is_none() {
            let within = std::path::Path::new(&grant.folder).strip_prefix(&opening.grant.folder);
            let within = within.ok().and_then(std::path::Path::to_str);
            kept.folder = within.filter(|f| !f.is_empty()).map(Into::into);
        }
        // One that can also change things may still be asked to only look.
        if kept.mode.is_none()
            && grant
                .tools
                .iter()
                .all(|t| (parts.classify)(t) == Kind::Read)
        {
            kept.mode = Some(crate::WorkerMode::ReadOnly);
        }
        let brief = self.brief(&kept).await?;
        Ok(Offer {
            grant: grant.clone(),
            resumed: Some(last.start.child.clone()),
            route,
            brief,
        })
    }

    pub(super) fn children_book(&self, items: &[Item]) -> Result<Children, Error> {
        Children::replay(self.session.key(), self.session.run(), items)
            .map_err(|_| Error::Invalid("invalid child history"))
    }

    pub(super) async fn authorize_child(
        &mut self,
        allowed: psys_permission::Allowed,
        offer: Offer,
        carry: Option<Json>,
    ) -> Result<(), Error> {
        let act = allowed.call().act;
        let (call_id, call) = self.call(act)?;
        let (name, background) = if call.tool == CODE_TOOL {
            script::parse(&call.args).map_err(|_| Error::Invalid("missing program"))?;
            (CODE_TOOL.into(), false)
        } else {
            let task = WorkerSpec::parse(&call.args).ok_or(Error::Invalid("missing child task"))?;
            (task.name, task.background == Some(true))
        };
        let start = ChildStarted {
            call_id,
            child: match offer.resumed {
                Some(child) => child,
                None => key(&name, self.session.key())?,
            },
            grant: offer.grant,
            carry,
            route: offer.route,
            brief: offer.brief,
        };
        let mut book = self.children_book(self.session.items()?)?;
        match self.session.begin(vec![allowed]).await {
            Ok(_) => {}
            // A crash after begin but before the batch below leaves the
            // same proposal under judgment. Policy has just allowed it again.
            Err(psys_session_journal::Refused::Duplicate)
                if self
                    .session
                    .proposed(self.session.run(), act.id)
                    .is_some_and(|seq| seq <= self.opened)
                    && !book.pending().any(|c| c.call_id == start.call_id) => {}
            Err(psys_session_journal::Refused::Store(e)) => return Err(e.into()),
            Err(_) => return Err(Error::Invalid("child authorization rejected")),
        }
        // The queued Spawn cannot run until both the start and reducer input
        // have synced. Verify the actual receipt against the pre-write book.
        let (id, rev) = (act.id, act.rev);
        self.transition(
            if background {
                Input::Background { id, rev }
            } else {
                Input::Allowed { id, rev }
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
