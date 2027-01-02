// SPDX-License-Identifier: AGPL-3.0-only
//! The journal of this conversation under its exclusive lock, and how it goes on.
use super::{access::Access, settings::Settings, storage::Storage, *};
use crate::calls::Plan;
use psys_kit::{contexts::Fixed, exclusions::Exclusions, hands::PlanMode};
use psys_permission::Gate;
use std::collections::BTreeMap;

/// What a conversation opens with, before anything of it is recorded.
pub(super) struct Prepared {
    pub opening: Opening,
    /// The instructions of a new conversation. A recorded one keeps its own.
    pub behavior: Option<psys_behavior::Behavior>,
    pub kit: Option<Fixed>,
    pub worker: Option<psys_runtime::Worker>,
    pub kits: BTreeMap<String, psys_runtime::Worker>,
}

pub(super) struct Conversation {
    pub exclusions: Exclusions,
    pub items: Vec<Item>,
    /// An earlier run is unfinished and goes on first.
    pub active: bool,
    pub skills: Vec<String>,
    pub start: Prepared,
    pub planning: PlanMode,
    /// A command that nobody watches may run a shell.
    pub unattended_shell: bool,
    /// What changed in the folder's instructions since.
    pub update: Option<String>,
    pub map_note: Option<String>,
}

/// What the runtime takes over. Whoever drops the writer last releases the lock.
pub(super) struct Held {
    pub writer: Locked,
    pub gate: Gate,
}

impl Conversation {
    pub fn resumed(&self) -> bool {
        !self.items.is_empty()
    }

    pub fn folder(&self) -> &Path {
        Path::new(&self.start.opening.grant.folder)
    }

    pub fn may_read(&self) -> bool {
        self.start
            .opening
            .grant
            .tools
            .iter()
            .any(|tool| tool == "read")
    }

    /// The last note that one of these names left.
    pub fn told(&self, ours: impl Fn(&str) -> bool) -> Option<&str> {
        let mut events = self.items.iter().rev().map(|item| &item.event);
        events.find_map(|event| match event {
            Entry::Note(name, note) if ours(name) => Some(note.text.as_str()),
            _ => None,
        })
    }
}

fn prepare(
    ask: Ask,
    settings: &Settings,
    store: &Storage,
    access: &Access,
    folder: &Folder,
    items: &[Item],
    (addition_bytes, via): (Option<usize>, Option<&str>),
) -> Result<(Prepared, (Calls, Plan)), Failure> {
    let Ask {
        app,
        product,
        options,
        rt,
        bridged,
        once,
        ..
    } = ask;
    let (pieria, external) = (settings.pieria, &access.external);
    let agent = &product.agent;
    let model = match recorded(items) {
        Some(saved) => saved.model,
        None => {
            config::model_with_default(options.model.as_deref(), agent.model.as_deref())
                .map_err(unset)?
                .model
        }
    };
    let calls = switch::opening(&settings.calls, &model, via)?;
    let mut tools = access.reach.tools();
    if settings.moirai {
        tools.extend(crate::memory::tools());
    }
    tools.push(crate::status::tool());
    tools.push(crate::guide::manual().tool());
    if crate::git::in_use() {
        tools.push(psys_kit::forge::tool());
    }
    if store.stores.is_some() {
        tools.push(psys_kit::originals::tool());
    }
    if store.connected.browser.is_some() {
        tools.push(psys_kit::browser::tool());
    }
    if store.connected.desktop.is_some() {
        tools.push(psys_kit::desktop::tool());
    }
    if access.scenarios {
        tools.push(psys_kit::scenario::tool());
    }
    if settings.opens_spaces && !bridged {
        tools.push(psys_kit::space::tool());
    }
    if access.own_side {
        tools.push(crate::pieria::persona::tool());
    }
    let mut opening = super::super::settings(
        (product, &calls),
        &store.key,
        options,
        folder,
        items,
        addition_bytes,
        tools,
    )?;
    if items.is_empty() {
        // The model can belong to another provider than the settings.
        if let Some(format) = calls.chat_format() {
            opening.format = format;
        }
        // A short name of its own model means the same one.
        if let Some(Endpoint::Service(service)) = calls.chat_endpoint()
            && let Some(name) = service.serves(&opening.model)
        {
            opening.model = name.into();
        }
        for absent in rt.block_on(external.offer(&mut opening, items)) {
            eprintln!("psyche: tool server {absent}");
        }
        if let Some(names) = &agent.tools {
            opening.tools.retain(|tool| names.contains(&tool.name));
            opening.grant.tools.retain(|tool| names.contains(tool));
        }
    }
    if app.bridge_scope.is_some() {
        if opening.grant.folder != folder.path || !settings.engines.is_empty() {
            return Err(Failure::new(Exit::Session, "incompatible bridge session"));
        }
        opening.tools.retain(|t| crate::t3::Scope::allows(&t.name));
        opening.grant.tools.retain(|t| crate::t3::Scope::allows(t));
    }
    let plan = calls
        .plan(
            opening.format,
            &opening.model,
            &opening.effort,
            opening.thinking.as_ref(),
            opening.max_output,
        )
        .map_err(unset)?;
    if items.is_empty() {
        routes::describe(&plan, &mut opening);
    }
    // Instructions that replace the agent's also replace its kit's.
    let guided = items.is_empty() && options.instructions.is_none();
    let behavior = match guided && pieria {
        true => Some(product.behavior(&opening.tools, once, settings.village_on)?),
        false => None,
    };
    // The kit's tool ceiling applies even when instructions are disabled.
    let worker = if pieria || agent.worker.is_some() {
        let mut worker = product.worker(&opening.tools)?;
        if !pieria {
            worker.fixed.clear();
        }
        Some(worker)
    } else {
        None
    };
    // A client that fixes its own tools also fixes what its agent does.
    let kits = match bridged {
        true => Default::default(),
        false => access.contexts.workers(&opening.tools, pieria)?,
    };
    let mut kit = None;
    if items.is_empty() && !bridged {
        kit = access
            .contexts
            .open(agent, &mut opening, &kits, once)
            .filter(|_| guided);
        if product.code_mode {
            psys_kit::code_mode::offer(&mut opening, psys_kit::code_mode::program_tool);
        }
        // A product that names its tools wants each of them at hand.
        if agent.tools.is_none() {
            psys_kit::tool_help::shorten(&mut opening, &hands::rare());
        }
    }
    known_tools(&folder.child_allow, &opening, external)?;
    let start = Prepared {
        opening,
        behavior,
        kit,
        worker,
        kits,
    };
    Ok((start, (calls, plan)))
}

pub(super) fn open(
    ask: Ask,
    settings: &Settings,
    store: &Storage,
    access: &Access,
    resume: bool,
    folder: &mut Folder,
) -> Result<(Conversation, Held, (Calls, Plan)), Failure> {
    let Ask {
        product, options, ..
    } = ask;
    let (db, key) = (&store.db, &store.key);
    let session = |cause: std::io::Error| Failure(Exit::Session, cause.to_string());
    let mut fresh = None;
    let file = match db.resume(key) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !resume => {
            // Validate before reserving a durable name for a new session.
            let new = prepare(ask, settings, store, access, folder, &[], (None, None))?;
            fresh = Some(new);
            db.create(key)
        }
        file => file,
    };
    let mut writer = Locked::new(file.map_err(session)?, folder.files.clone());
    let gate = hands::gate();
    let journal = Session::open(key.clone(), RunId(1), &gate, writer.clone());
    let journal = ask.rt.block_on(journal).map_err(storage)?;
    let items = journal.items().map_err(storage)?.to_vec();
    let addition_bytes = recorded_addition_bytes(journal.read())?;
    folder.files.restore(journal.read()).map_err(storage)?;
    let via = switch::Via::recorded(journal.read());
    if index::parent(&items).is_some() {
        return Err(Failure::new(Exit::Session, "resume the parent session"));
    }
    let exclusions = Exclusions::open_with_log(ask.dir, &key.owner, store.policy.clone())
        .map_err(|cause| Failure::new(Exit::Session, cause))?;
    let update = match items.is_empty() {
        true => None,
        false => crate::guides::on_resume(&items, &folder.guides),
    };
    // A client that fixes its own tools has no use for the folder's map.
    let map_note = match ask.bridged {
        true => None,
        false => crate::map::on_open(&items, folder.path.as_ref()),
    };
    let pending_answer = items.last().is_some_and(|item| {
        psys_session_journal::publication::Publication::pending(journal.read(), item.run)
    });
    drop(journal);
    let (start, route) = match fresh {
        Some(fresh) => fresh,
        None => {
            let via = via.as_ref().and_then(|(_, via)| via.as_deref());
            let before = (addition_bytes, via);
            prepare(ask, settings, store, access, folder, &items, before)?
        }
    };
    if items.is_empty()
        && (start.behavior.is_some() || start.kit.is_some())
        && !folder.instructions.fixed.is_empty()
    {
        writer.addition_bytes = Some(folder.instructions.fixed.len());
    }
    let active = pending_answer
        || items.last().is_some_and(|last| {
            let mut run = items.iter().rev().take_while(|i| i.run == last.run);
            !run.clone().any(|i| matches!(i.event, Entry::Ended { .. }))
                && run.any(|i| matches!(i.event, Entry::Words(_) | Entry::Loop(_)))
        });
    let skills = options.skills.iter().map(|(_, skill)| skill);
    let skills = skills.filter(|skill| !start.opening.fixed.contains(*skill));
    let skills: Vec<_> = skills.cloned().collect();
    if active && (options.mode.is_some() || !skills.is_empty()) {
        return Err(Failure::new(
            Exit::Session,
            "finish the active turn before changing mode or requesting skills",
        ));
    }
    // Only host note names select policy. No model or note text can grant access.
    use psys_harness::Reach as Standing;
    let standing = match options.mode {
        Some(WorkMode::Plan) => Standing::Look,
        Some(WorkMode::Default) => Standing::Act,
        None => crate::door::standing(&items).reach,
    };
    let plans = standing != Standing::Act;
    let planning = PlanMode::new(plans);
    if standing == Standing::Probe {
        planning.probe();
    }
    let shell = |name: &String| name == "all" || name == "shell";
    let unattended_shell = !plans
        && ask.once
        && (access.reach == Reach::Workspace || folder.child_allow.iter().any(shell));
    let allowed = access.contexts.allowed(&product.agent);
    let workspace = match product.approvals {
        Approvals::Every => None,
        Approvals::Workspace => Some(hands::Workspace::at(Path::new(
            &start.opening.grant.folder,
        ))?),
    };
    let gate = match &ask.app.bridge_scope {
        Some(scope) => scope.gate(key, plans, allowed, workspace),
        None => hands::external_gate(
            key.clone(),
            std::mem::take(&mut folder.child_allow),
            planning.clone(),
            allowed,
            workspace,
            access.external.read_only(),
        ),
    };
    let talk = Conversation {
        exclusions,
        items,
        active,
        skills,
        start,
        planning,
        unattended_shell,
        update,
        map_note,
    };
    Ok((talk, Held { writer, gate }, route))
}
