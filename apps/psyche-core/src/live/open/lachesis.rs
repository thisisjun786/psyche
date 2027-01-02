// SPDX-License-Identifier: AGPL-3.0-only
//! The behavior of the agent: its rules, its person, the contacts it may make and its news.
use super::{access::Access, clotho::World, storage::Storage, tools::Tools, *};
use crate::pieria::{contacts::Contacts, host, notices, questions, reports::Postman};
use psys_behavior::{habits::Habits, lachesis::Lachesis, notices::Notices, persona::Persona};

pub(super) struct Behavior {
    pub engine: Option<Lachesis>,
    pub talk: Arc<host::Talk>,
    pub postman: Arc<Postman>,
    pub questions: Option<Arc<questions::Questions>>,
    /// What the person asked to be called, and not the fixed owner of the records.
    pub called: Option<String>,
    pub contacts: Option<Arc<Contacts>>,
    pub news: Option<Arc<Notices>>,
    /// The conversation only works, without company.
    pub working: bool,
}

impl Behavior {
    pub fn rules(&self) -> Option<&Arc<Habits>> {
        self.engine.as_ref()?.habits.as_ref()
    }

    fn persona(&self) -> Option<&Arc<Persona>> {
        self.engine.as_ref()?.persona.as_ref()
    }
}

pub(super) fn open(
    ask: Ask,
    base: &Base,
    world: &World,
    tools: &Tools,
    assembly: &mut Assembly,
) -> Result<Behavior, Failure> {
    let Base {
        settings,
        storage: store,
        access,
        talk,
        models,
    } = base;
    let Ask { product, once, .. } = ask;
    let Storage { db, key, seat, .. } = store;
    let Access { switches, .. } = access;
    let (exclusions, opening) = (&talk.exclusions, &talk.start.opening);
    let folder = &opening.grant.folder;
    let said = Arc::new(host::Talk {
        db: db.clone(),
        key: key.clone(),
        exclusions: exclusions.clone(),
    });
    let questions = if switches.decisions && settings.pieria {
        let (seat, owner) = (seat.clone(), key.owner.clone());
        let questions = questions::open(seat, owner, folder, exclusions.clone());
        ask.announced(questions.open())?;
        Some(Arc::new(questions))
    } else {
        None
    };
    let mut postman = Postman::new(ask.dir, key, db.clone(), ask.events.clone());
    // One command ends with its own turn.
    postman.stays = !once;
    let mut all = Behavior {
        engine: None,
        talk: said,
        postman: Arc::new(postman),
        questions,
        called: None,
        contacts: None,
        news: None,
        working: product.works(once),
    };
    if settings.pieria {
        let rules = switches.adaptation.is_some() || switches.contacts.is_some();
        let core = psys_behavior::lachesis::Core {
            store: psys_behavior::host::Store::new(seat.clone()),
            host: Arc::new(host::Desk(exclusions.clone())),
            talk: all.talk.clone(),
            judges: Arc::new(models.bench.clone()),
            key: key.clone(),
            origin: all.postman.origin.clone(),
        };
        let chosen = psys_behavior::lachesis::Settings {
            parts: product.parts(rules)?,
            reach: psys_behavior::habits::Reach {
                agent: product.behaves(),
                project: Some(psys_kit::project::id(folder)),
            },
            repetitions: switches.adaptation,
            contacts: switches.contacts.clone(),
            temper: Product::temper()?,
        };
        let engine = Lachesis::new(core, chosen);
        ask.announced(engine.open())?;
        engine.register(&mut assembly.plugs, !all.working);
        all.engine = Some(engine);
    }
    if !ask.bridged {
        assembly.parts.child_brief = Some(brief(base, tools, all.engine.clone()));
    }
    if let Some(engine) = all.engine.clone() {
        tools.advisor.follow(move || {
            let engine = engine.clone();
            Box::pin(async move {
                engine.approved().await.unwrap_or_else(|cause| {
                    eprintln!("psyche: An answer was not compared with the rules. {cause}");
                    vec![]
                })
            })
        });
    }
    if let Some(rules) = all.rules() {
        // Nothing else fills it.
        let _ = tools.rules.set(rules.clone());
    }
    if let Some(persona) = all.persona() {
        all.called = ask.announced(persona.state(Wall.now()))?.name;
    }
    if let Some(room) = all.engine.as_ref().and_then(|engine| engine.room.clone()) {
        all.contacts = Some(Arc::new(Contacts {
            room: room.clone(),
            agent: key.owner.clone(),
            folder: talk.folder().canonicalize()?,
            may_read: talk.may_read(),
            exclusions: exclusions.clone(),
            postman: all.postman.clone(),
        }));
        // News needs a space that it can come from, and a person who wants to be told anything at
        // all. What the field of the coding agent finds waits quietly in the same queue.
        let spaces = &world.attached;
        let heard = !(spaces.watching.is_empty() && spaces.meeting.is_empty());
        if !once && !ask.bridged && (heard || settings.opens_spaces) {
            let news = ask.announced(notices::open(notices::Ground {
                seat: seat.clone(),
                host: Arc::new(host::Desk(exclusions.clone())),
                talk: all.talk.clone(),
                judges: Arc::new(models.bench.clone()),
                agent: product.behaves(),
                room,
            }))?;
            let untold = psys_behavior::notices::Untold(news.clone());
            assembly.plugs.heard.push(Box::new(untold));
            all.news = Some(news);
        }
    }
    tools.tidying.bind(
        all.persona().cloned(),
        seat.clone(),
        key.owner.clone(),
        settings.moirai,
        all.working,
    );
    Ok(all)
}

/// Gives each child what holds for its work. The model of the child is suggested beside it.
fn brief(
    Base {
        storage: store,
        access,
        talk,
        ..
    }: &Base,
    tools: &Tools,
    engine: Option<Lachesis>,
) -> Arc<psys_runtime::ChildBrief> {
    let (planning, goals) = (talk.planning.clone(), tools.goals.clone());
    let (talks, parent, noted) = (store.db.clone(), store.key.clone(), tools.noted.clone());
    let (placer, contexts) = (tools.placer.clone(), access.contexts.clone());
    Arc::new(move |items, spec| {
        // The child starts as it was asked, without waiting for this.
        if let Some(placer) = placer.clone().filter(|_| placing::open(spec))
            && let Some(run) = items.last().map(|item| item.run)
        {
            let (talks, parent, noted) = (talks.clone(), parent.clone(), noted.clone());
            let (items, spec) = (items.to_vec(), spec.clone());
            tokio::spawn(async move {
                let sources = psys_kit::advisor::Advisor::sources(&talks, &parent, run);
                if let Some(text) = placer.child(&spec, &items, sources).await {
                    noted.tell(run, psys_kit::advisor::About::Turn, &text);
                }
            });
        }
        let (planning, goals, contexts) = (planning.clone(), goals.clone(), contexts.clone());
        let engine = engine.clone();
        Box::pin(async move {
            let rules = match &engine {
                Some(engine) => engine.held().await.unwrap_or_else(|cause| {
                    eprintln!("psyche: A child starts without the rules. {cause}");
                    Default::default()
                }),
                None => Default::default(),
            };
            let kit = |kind: &str| contexts.page(kind);
            crate::door::brief(items, spec, &planning, &goals, &rules, &kit).await
        })
    })
}
