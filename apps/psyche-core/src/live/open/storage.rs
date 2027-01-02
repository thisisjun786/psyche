// SPDX-License-Identifier: AGPL-3.0-only
//! The engine records, the journals and the stores of originals.
use super::{settings::Settings, *};

pub(super) struct Storage {
    /// Originals of what the person connected.
    pub stores: Option<crate::originals::Stores>,
    pub connected: crate::connections::Connections,
    /// The recall index, if PostgreSQL holds the engine records.
    pub durable: Option<Arc<crate::recall::RecallIndex>>,
    pub db: Sessions,
    pub views: crate::views::Views,
    pub policy: Option<Arc<dyn psys_kit::exclusions::RuleLog>>,
    /// What teaches models later, unless the owner turned that off.
    pub collection: Option<crate::corpus::Collection>,
    /// Where the collection stands, also while nothing is added to it.
    pub collected: Option<crate::corpus::Place>,
    pub seat: Arc<dyn psys_kit::seat::CoreSeat>,
    pub key: SessionKey,
    /// Why the folder stays in files although nobody chose that.
    pub notice: Option<String>,
}

pub(super) fn open(ask: Ask, settings: &mut Settings) -> Result<Storage, Failure> {
    let (dir, owner) = (ask.dir, &ask.product.owner);
    let setting = std::env::var_os(crate::database::SETTING);
    let named = ask.options.session.as_deref();
    let named = named.map(|name| index::session(owner, name));
    let select = crate::seat::select_with_notice(dir, setting.as_deref(), &mut settings.hidden);
    let crate::seat::Selected {
        seat,
        policy,
        index: durable,
        views,
        corpus,
        db,
        place,
        collection: collected,
        notice,
    } = ask.rt.block_on(select).map_err(|Failure(code, cause)| {
        let cause = crate::forget::unreachable(cause, dir, named.as_ref(), false);
        Failure(code, cause)
    })?;
    // A client that fixes its own tools brings its own sources too.
    let connected = match ask.bridged {
        true => Default::default(),
        false => crate::connections::Connections::load()?,
    };
    let stores = crate::originals::Stores::open(&connected, place.as_ref(), &db, owner);
    let stores = ask.rt.block_on(stores)?;
    if let Some(declared) = &settings.declared {
        // A space that was made as fiction never opens as real, nor the reverse.
        let known = declared.known(seat.as_ref(), views.clotho.as_ref(), owner);
        declared.settle(&ask.rt.block_on(crate::seat::announced(known))?)?;
    }
    let key = named.unwrap_or_else(|| {
        let name = format!("s{}-{}", Wall.now().0, std::process::id());
        index::session(owner, &name)
    });
    Ok(Storage {
        stores,
        connected,
        durable: durable.map(Arc::new),
        db,
        views,
        policy,
        collection: corpus.map(crate::corpus::Collection::new),
        collected,
        seat,
        key,
        notice,
    })
}
