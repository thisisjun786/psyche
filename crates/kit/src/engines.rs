// SPDX-License-Identifier: AGPL-3.0-only
//! What a core lets each engine write, and which required part of a run each
//! background worker stands for. The core declares both in one table.
use psys_outlets::stream;
use psys_runtime::Module;
use psys_types::Owner;
use std::sync::Arc;

/// The proposal kinds one engine may commit.
#[derive(Clone, Copy, Debug)]
pub enum Kinds {
    Exact(&'static str),
    Prefix(&'static str),
}

impl Kinds {
    fn covers(self, kind: &str) -> bool {
        match self {
            Self::Exact(name) => kind == name,
            Self::Prefix(prefix) => kind.starts_with(prefix),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Engine {
    /// The name of its worker, which is also its name in the seat. One that ends with `/`
    /// stands for every name that goes on from there, such as `space/` for each space.
    pub name: &'static str,
    /// The part of the run that stops when its worker cannot go on. Use the
    /// name the engine's plugs were declared under.
    pub module: Module,
    pub kinds: &'static [Kinds],
}

/// Every engine a core plugs in. An engine that is not listed writes nothing.
#[derive(Clone, Debug, Default)]
pub struct Engines(Arc<[Engine]>);

impl Engines {
    /// # Errors
    /// Two entries for one engine would make its rights depend on their order.
    pub fn new(engines: Vec<Engine>) -> Result<Self, &'static str> {
        let twice = |(i, engine): (usize, &Engine)| {
            engines[..i].iter().any(|before| before.name == engine.name)
        };
        if engines.iter().enumerate().any(twice) {
            return Err("an engine is declared twice");
        }
        Ok(Self(engines.into()))
    }

    fn get(&self, name: &str) -> Option<&Engine> {
        let exact = self.0.iter().find(|engine| engine.name == name);
        exact.or_else(|| {
            self.0.iter().find(|engine| {
                let rest = name.strip_prefix(engine.name);
                engine.name.ends_with('/') && rest.is_some_and(|rest| !rest.is_empty())
            })
        })
    }

    /// The part a listed engine stands for. `None` if this core brings none.
    #[must_use]
    pub fn attached(&self, name: &str) -> Option<Module> {
        self.get(name).map(|engine| engine.module.clone())
    }

    /// The kind policy for every handle that can publish proposals. The worker of one space
    /// never writes into the stream of another.
    #[must_use]
    pub fn allows(&self, engine: &str, owner: &Owner, kind: &str) -> bool {
        let space = owner.agent().strip_prefix("@space:");
        if let (Some(own), Some(space)) = (engine.strip_prefix(stream::SPACE), space)
            && own != space
        {
            return false;
        }
        self.get(engine)
            .is_some_and(|engine| engine.kinds.iter().any(|kinds| kinds.covers(kind)))
    }

    /// A worker nobody declared is the runtime's own work.
    #[must_use]
    pub fn module(&self, worker: &str) -> Module {
        self.get(worker)
            .map_or(Module::Icarus, |engine| engine.module.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(name: &'static str, kinds: &'static [Kinds]) -> Engine {
        Engine {
            name,
            module: Module::Engine(name.into()),
            kinds,
        }
    }

    #[test]
    fn an_engine_writes_only_its_own_kinds() {
        let engines = Engines::new(vec![
            engine("ledger", &[Kinds::Exact("fact")]),
            engine("tide", &[Kinds::Prefix("tide_")]),
        ])
        .unwrap();
        let owner = Owner::new("p", "u", "a").unwrap();
        for (name, kind, allowed) in [
            ("ledger", "fact", true),
            ("ledger", "facts", false),
            ("ledger", "tide_turn", false),
            ("tide", "tide_turn", true),
            ("tide", "fact", false),
            ("unknown", "fact", false),
        ] {
            assert_eq!(engines.allows(name, &owner, kind), allowed, "{name} {kind}");
        }
        assert_eq!(engines.module("tide"), Module::Engine("tide".into()));
        assert_eq!(engines.module("unknown"), Module::Icarus);
    }

    #[test]
    fn every_space_writes_its_own_stream_and_no_other() {
        let engines = Engines::new(vec![
            engine("space/", &[Kinds::Prefix("space_")]),
            engine("clotho", &[Kinds::Prefix("clotho_")]),
        ])
        .unwrap();
        let owner = |agent: &str| Owner::new("p", "u", agent).unwrap();
        for (name, agent, kind, allowed) in [
            ("space/harbor", "@space:harbor", "space_change", true),
            ("space/harbor", "@space:attic", "space_change", false),
            ("space/harbor", "@space:harbor", "world_event", false),
            // `psyche advise` keeps its advice under a name of its own.
            ("space/advisory", "advisory", "space_advice", true),
            ("space/", "@space:harbor", "space_change", false),
            ("spaces", "@space:harbor", "space_change", false),
            ("clotho", "@space:harbor", "clotho_space_opened", true),
        ] {
            let allows = engines.allows(name, &owner(agent), kind);
            assert_eq!(allows, allowed, "{name} {agent} {kind}");
        }
        assert_eq!(engines.module("space/attic"), engines.module("space/"));
    }

    #[test]
    fn one_engine_has_one_entry() {
        let twice = vec![engine("ledger", &[]), engine("ledger", &[])];
        assert!(Engines::new(twice).is_err());
    }
}
