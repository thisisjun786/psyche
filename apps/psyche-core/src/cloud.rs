// SPDX-License-Identifier: AGPL-3.0-only
//! Optional services that answer with models for one key of the owner. They are
//! no subscriptions and no shared address: each has its own fixed list of models,
//! and a conversation goes there only if its model or route was chosen.
use crate::{
    accessory::{self, Keys},
    live::Wall,
};
use psys_model::{
    Gateway,
    coralbricks::{self, Coral},
    stencil::{self, Cloud},
};
use psys_types::ModelError;
use std::{
    ffi::OsString,
    sync::{Arc, OnceLock},
};

/// The names of the routes in journals, settings and `/model`.
const PASS: &str = "omp-pass";
const CORAL: &str = "coralbricks";

const KEYS: Keys = Keys {
    names: ["PSYCHE_KEY_CORALBRICKS", "CORALBRICKS_API_KEY"],
    file: ".config/psyche/coralbricks.key",
    keychain: "PSYCHE_CORALBRICKS_KEYCHAIN",
};
const URL: &str = "CORALBRICKS_BASE_URL";

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Service {
    Pass(Cloud),
    Coral(Coral),
}

/// The name for a person of the route with this name.
pub(crate) fn title_of(name: &str) -> Option<&'static str> {
    match name {
        PASS => Some("OMP Pass"),
        CORAL => Some("CoralBricks"),
        _ => None,
    }
}

impl Service {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Pass(_) => PASS,
            Self::Coral(_) => CORAL,
        }
    }

    pub fn models(&self) -> &'static [&'static str] {
        match self {
            Self::Pass(_) => &stencil::CHAT_MODELS,
            Self::Coral(_) => &coralbricks::MODELS,
        }
    }

    /// For a conversation without a model of its own.
    pub fn chat_model(&self) -> &'static str {
        self.models()[0]
    }

    /// The service's own name of this model. The maker may be left out.
    pub fn serves(&self, model: &str) -> Option<&'static str> {
        let short = |name: &str| name.rsplit('/').next() == Some(model);
        let mut all = self.models().iter().copied();
        all.find(|name| *name == model || short(name))
    }

    pub fn open(&self, affinity: &str) -> Result<Gateway, ModelError> {
        let (affinity, clock) = (affinity.to_owned(), Arc::new(Wall));
        match self {
            Self::Pass(cloud) => cloud.chat(affinity, clock, |_| {}),
            Self::Coral(coral) => coral.chat(affinity, clock, |_| {}),
        }
    }

    pub fn hidden(&self) -> &str {
        match self {
            Self::Pass(cloud) => cloud.hidden(),
            Self::Coral(coral) => coral.hidden(),
        }
    }

    /// Whether earlier requests learned that it does not answer now.
    pub fn resting(&self) -> bool {
        match self {
            Self::Pass(_) => false,
            Self::Coral(coral) => coral.resting(),
        }
    }

    /// The model for background work, where the service is made for it.
    pub fn background_model(&self) -> Option<&'static str> {
        match self {
            Self::Pass(_) => None,
            Self::Coral(_) => Some(coralbricks::VALUE),
        }
    }

    /// The most output tokens of one answer, if the service says so.
    pub fn max_output(&self) -> Option<u32> {
        match self {
            Self::Pass(_) => None,
            Self::Coral(_) => Some(coralbricks::MAX_OUTPUT),
        }
    }
}

/// The services with a usable key in this process. The pass comes first, so it
/// answers for a model that both have. The first call reads the settings and
/// warns about a key that cannot be used.
pub(crate) fn services() -> &'static [Service] {
    static SERVICES: OnceLock<Vec<Service>> = OnceLock::new();
    SERVICES.get_or_init(|| {
        let pass = crate::stencil::pass().and_then(crate::stencil::Pass::chat);
        let keychain = || accessory::in_keychain(CORAL);
        let coral = coral(|name| std::env::var_os(name), &keychain);
        let coral = coral.unwrap_or_else(|why| {
            crate::report()(&format!(
                "CoralBricks is not used, because {why}. Everything goes on without it"
            ));
            None
        });
        let pass = pass.cloned().map(Service::Pass);
        pass.into_iter().chain(coral.map(Service::Coral)).collect()
    })
}

/// `Ok(None)` without a key.
///
/// # Errors
/// Names what is wrong with the key or the address, never its value.
fn coral(
    env: impl Fn(&str) -> Option<OsString>,
    keychain: &dyn Fn() -> Result<String, String>,
) -> Result<Option<Coral>, String> {
    let Some((place, key)) = KEYS.find(&env, keychain)? else {
        return Ok(None);
    };
    let url = accessory::set(&env, URL);
    let ready = Coral::new(&key, None).map_err(|_| format!("{place} holds no usable key"))?;
    match url {
        None => Ok(Some(ready)),
        Some(url) => Coral::new(&key, Some(&url))
            .map(Some)
            .map_err(|_| format!("{URL} is not a safe address")),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn pass() -> Service {
        Service::Pass(Cloud::new("pass-key-marker").unwrap())
    }

    pub(crate) fn bricks() -> Service {
        Service::Coral(Coral::new("coral-key-marker", None).ok().unwrap())
    }

    #[test]
    fn a_key_alone_turns_the_service_on_and_a_wrong_one_names_its_place() {
        let read = |set: &[(&str, &str)]| {
            let env = |name: &str| {
                let found = set.iter().find(|(key, _)| *key == name);
                found.map(|(_, value)| value.into())
            };
            coral(env, &|| panic!("nobody asked for the keychain"))
        };
        assert!(read(&[]).ok().unwrap().is_none());
        for name in KEYS.names {
            let found = read(&[(name, "coral-key-marker")]).ok().unwrap().unwrap();
            assert_eq!(found.hidden(), "coral-key-marker");
        }
        for wrong in [
            (KEYS.names[0], "key marker"),
            (URL, "http://marker.invalid"),
        ] {
            let why = read(&[wrong, (KEYS.names[1], "coral-key")]).err().unwrap();
            assert!(why.contains(wrong.0) && !why.contains("marker"), "{why}");
        }
    }

    #[test]
    fn the_pass_knows_its_models_with_or_without_their_maker() {
        let (pass, coral) = (pass(), bricks());
        for model in ["deepseek/deepseek-v4.1-flash", "deepseek-v4.1-flash"] {
            assert_eq!(pass.serves(model), Some("deepseek/deepseek-v4.1-flash"));
        }
        assert_eq!(
            coral.serves("deepseek-v4.1-flash"),
            Some("deepseek-v4.1-flash")
        );
        assert_eq!(pass.serves("deepseek-v4.1-flash-value"), None);
        assert_eq!(pass.serves("glm-5.4"), Some("zai/glm-5.4"));
        assert_eq!(coral.serves("gpt-6.2-sol"), None);
    }
}
