// SPDX-License-Identifier: AGPL-3.0-only
//! Korean search by meaning through OpenGateway, if the owner has a key. The
//! vectors of two models cannot be compared, so the choice between this and the
//! local model for the main index stands for a whole session. While the service
//! is away after that, the local model searches an index of its own, or words
//! alone do without one. The next update adds the vectors the service missed.
use crate::{
    accessory::{self, Keys},
    models::EMBED,
    recall::RecallIndex,
};
use psys_cognition::mind::ports::Embed;
use psys_model::lanes::{OpenGateway, OpenGatewaySettings};
use psys_outlets::receipt::Receipts;
use psys_types::Owner;
use std::{
    ffi::OsString,
    sync::{Arc, OnceLock},
};

const KEYS: Keys = Keys {
    names: ["PSYCHE_KEY_OPENGATEWAY", "OPENGATEWAY_API_KEY"],
    file: ".config/psyche/opengateway.key",
    keychain: "PSYCHE_OPENGATEWAY_KEYCHAIN",
};
pub(crate) const ACCOUNT: &str = "opengateway";
const URL: &str = "OPENGATEWAY_BASE_URL";
const MODEL: &str = "PSYCHE_OPENGATEWAY_MODEL";
const DIMENSIONS: &str = "PSYCHE_OPENGATEWAY_DIMENSIONS";

/// The service of this process. The first call reads the settings and warns
/// about one that cannot be used.
pub(crate) fn service() -> Option<&'static OpenGateway> {
    static SERVICE: OnceLock<Option<OpenGateway>> = OnceLock::new();
    let open = || {
        let keychain = || accessory::in_keychain(ACCOUNT);
        read(|name| std::env::var_os(name), &keychain).unwrap_or_else(|why| {
            crate::report()(&format!(
                "OpenGateway is not used, because {why}. The local embedding model is"
            ));
            None
        })
    };
    SERVICE.get_or_init(open).as_ref()
}

/// `Ok(None)` without a key, or if the owner chose another embedding model.
///
/// # Errors
/// Names what is wrong, never a value.
fn read(
    env: impl Fn(&str) -> Option<OsString>,
    keychain: &dyn Fn() -> Result<String, String>,
) -> Result<Option<OpenGateway>, String> {
    if env(EMBED).is_some_and(|model| !model.is_empty()) {
        return Ok(None);
    }
    let Some((_, key)) = KEYS.find(&env, keychain)? else {
        return Ok(None);
    };
    let set = |name| accessory::set(&env, name);
    let dims = set(DIMENSIONS).map(|dims| dims.parse());
    let settings = OpenGatewaySettings {
        key,
        url: set(URL),
        model: set(MODEL),
        dims: dims
            .transpose()
            .map_err(|_| format!("{DIMENSIONS} is not a number"))?,
    };
    let clock = Arc::new(crate::live::Wall);
    // Nothing is sent before `chosen` says where the receipts go.
    OpenGateway::open(settings, clock, Arc::new(|_| {}))
        .map(Some)
        .map_err(|why| why.0)
}

/// The service, if this session should use it. An index that already holds its
/// vectors waits for it, and the local model stands in meanwhile. Building it
/// again with the local model, and then once more, would send every memory again.
pub(crate) async fn chosen(
    index: Option<&RecallIndex>,
    owner: &Owner,
    receipts: Receipts,
) -> Option<Arc<dyn Embed>> {
    let service = service()?.reporting(receipts);
    let Err(why) = service.ready().await else {
        return Some(Arc::new(service));
    };
    let held = match index {
        Some(index) => index.space(owner).await,
        None => None,
    };
    let keeps = held == Some(service.space());
    let meanwhile = if keeps {
        "Until it answers, memories are found with the local embedding model, or by words if psyche models fetch has not brought it".to_owned()
    } else {
        "This session uses the local embedding model".into()
    };
    crate::report()(&format!("OpenGateway does not answer ({why}). {meanwhile}"));
    keeps.then(|| Arc::new(service) as _)
}

#[cfg(test)]
#[path = "opengateway/tests.rs"]
mod tests;
