// SPDX-License-Identifier: AGPL-3.0-only
//! Open one conversation in order: settings, storage, access, the journal, models,
//! Clotho, tools, Lachesis, memory and the live session.
//!
//! Each stage owns what it opened. If one fails, the later stages are dropped before the
//! earlier ones, and the runtime last. That releases the journal before the storage below
//! it and ends every child process. Once the session is live, [`live`] closes it in order.
use super::*;
use psys_outlets::outlets::Plugs;

mod access;
mod clotho;
mod conversation;
mod lachesis;
mod live;
mod memory;
mod models;
mod settings;
mod storage;
mod tools;
mod workers;

/// What stays the same while one conversation opens.
#[derive(Clone, Copy)]
struct Ask<'a> {
    app: &'a App,
    product: &'a Product,
    dir: &'a Path,
    options: &'a Options,
    events: &'a SyncSender<session::Input>,
    rt: &'a tokio::runtime::Runtime,
    /// One command ends with its answer. Anyone else stays to choose again.
    once: bool,
    /// A client that fixes its own tools also fixes what its agent does.
    bridged: bool,
}

/// What the engines are built on. The fields drop in this order, the latest stage first.
struct Base {
    models: models::Models,
    talk: conversation::Conversation,
    access: access::Access,
    storage: storage::Storage,
    settings: settings::Settings,
}

/// The runtime before it starts. Each engine registers what it adds to a request.
struct Assembly {
    plugs: Plugs,
    parts: Parts,
}

impl Ask<'_> {
    /// A person follows a screen that can replace text.
    fn interactive(&self) -> bool {
        self.options.interactive && !self.bridged
    }

    /// Wait for the records of an engine, and say so if it takes long.
    fn announced<T, E: AsRef<str>>(
        &self,
        work: impl Future<Output = Result<T, E>>,
    ) -> Result<T, Failure> {
        self.rt
            .block_on(crate::seat::announced(work))
            .map_err(|cause| Failure::new(Exit::Session, cause.as_ref()))
    }
}

fn unset(cause: impl Into<String>) -> Failure {
    Failure::new(Exit::Config, cause)
}

pub(super) fn open(
    app: &App,
    dir: &Path,
    options: &Options,
    start: Start,
    mut folder: Folder,
    events: SyncSender<session::Input>,
) -> Result<Bridge, Failure> {
    let product = app.product()?;
    let mut settings = settings::read(product, options)?;
    // Every stage drops before the runtime that its tasks and connections need.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let ask = Ask {
        app,
        product,
        dir,
        options,
        events: &events,
        rt: &rt,
        once: matches!(start, Start::Run(_)),
        bridged: app.bridge_scope.is_some(),
    };
    let storage = storage::open(ask, &mut settings)?;
    let access = access::decide(ask, &settings, &folder)?;
    let resume = matches!(start, Start::Resume);
    let (talk, held, route) =
        conversation::open(ask, &settings, &storage, &access, resume, &mut folder)?;
    let models = models::connect(ask, &mut settings, &storage, &talk, &held.writer, route)?;
    let base = Base {
        models,
        talk,
        access,
        storage,
        settings,
    };
    let world = clotho::open(ask, &base, Arc::downgrade(&held.writer.file))?;
    // A setting that cannot work is refused before the conversation takes any words.
    let later = workers::later(ask, &base, &world)?;
    let (tools, mut assembly) = tools::bind(ask, &base, held)?;
    let behavior = lachesis::open(ask, &base, &world, &tools, &mut assembly)?;
    let memory = memory::open(ask, &base, &behavior, &mut assembly.plugs)?;
    let words = match start {
        Start::Run(text) => Some(text),
        _ => None,
    };
    let all = live::Opening {
        memory,
        behavior,
        tools,
        world,
        later,
        base,
    };
    let live::Ready {
        live,
        opened,
        requested,
        erase,
        interrupted,
        key,
        db,
    } = live::start(ask, all, assembly, (resume, words), &mut folder)?;
    Bridge::new(rt, live, db, key, events, opened, interrupted)
        .map(|bridge| bridge.with_files(folder.files, requested, erase, folder.attachments))
}
