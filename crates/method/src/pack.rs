// SPDX-License-Identifier: AGPL-3.0-only
//! Packs bring methods. The engine holds none of its own, so a product that
//! chooses no pack gets an empty library. A pack is plain data compiled into
//! the program. Choosing one grants no tool and answers no approval.

use std::collections::BTreeSet;

use crate::format::{self, Catalog, Manifest, Scenario};
use crate::{Error, start};
use psys_types::Door;

/// The files of one subject: skills, work kits and scenarios.
#[derive(Debug)]
pub struct Pack {
    /// The word a product writes under `packs:`.
    pub name: &'static str,
    pub skills: &'static [Skill],
    pub kits: &'static [Kit],
    /// The ID and the YAML text of each scenario.
    pub scenarios: &'static [(&'static str, &'static str)],
    /// IDs that no scenario may use again, one on each line.
    pub retired: &'static str,
}

/// A skill of the release.
#[derive(Debug)]
pub struct Skill {
    pub name: &'static str,
    pub page: &'static [u8],
    /// Further files, by the path that opens them.
    pub files: &'static [(&'static str, &'static [u8])],
    pub open: Open,
}

/// Who can open a skill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Open {
    /// It stands in the catalog, and a model may select it.
    Catalog,
    /// Only a person who asks for it by name.
    OnRequest,
    /// The same, as long as the manifest of this kit offers it too.
    OnRequestFrom(&'static str),
}

/// A work kit, in the format of `KITS.md`.
#[derive(Debug)]
pub struct Kit {
    pub kind: &'static str,
    pub manifest: &'static str,
    /// The pages that its `context` can include. Without one an agent cannot
    /// name the kit.
    pub pages: &'static [(&'static str, &'static str)],
}

/// The packs one product chose. The default is none.
#[derive(Clone, Debug, Default)]
pub struct Packs(Vec<&'static Pack>);

impl Packs {
    /// Pick the packs a product names out of those its core was built with.
    ///
    /// # Errors
    /// Names a pack that the core does not have or that was chosen twice, and
    /// a skill, kit or scenario that two of the chosen packs carry.
    pub fn choose<'a>(
        built: &[&'static Pack],
        names: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, Error> {
        let mut chosen: Vec<&'static Pack> = Vec::new();
        for name in names {
            let pack = built
                .iter()
                .find(|pack| pack.name == name)
                .ok_or_else(|| Error::Unknown("pack", name.into()))?;
            if chosen.iter().any(|known| known.name == name) {
                return Err(Error::Twice("pack", name.into()));
            }
            chosen.push(pack);
        }
        let packs = Self(chosen);
        once("skill", packs.skills().map(|skill| skill.name))?;
        once("kit", packs.kits().map(|kit| kit.kind))?;
        once(
            "scenario",
            packs.each().flat_map(|p| p.scenarios).map(|s| s.0),
        )?;
        Ok(packs)
    }

    fn each(&self) -> impl Iterator<Item = &'static Pack> {
        self.0.iter().copied()
    }

    /// Their names, in the order of the product's declaration.
    pub fn names(&self) -> impl Iterator<Item = &'static str> {
        self.each().map(|pack| pack.name)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn skills(&self) -> impl Iterator<Item = &'static Skill> {
        self.each().flat_map(|pack| pack.skills)
    }

    pub fn kits(&self) -> impl Iterator<Item = &'static Kit> {
        self.each().flat_map(|pack| pack.kits)
    }

    /// Every kit of the chosen packs, read and checked.
    ///
    /// # Errors
    /// Fails on a manifest that is not in the kit format.
    pub fn manifests(&self) -> Result<Vec<Manifest>, format::Error> {
        self.kits()
            .map(|kit| Manifest::parse(kit.kind, kit.manifest))
            .collect()
    }

    /// Every scenario of the chosen packs, checked against their kits.
    /// Reading one turns nothing on and approves nothing.
    ///
    /// # Errors
    /// Fails on a scenario that is not in the format or that names a kit,
    /// playbook part or ID it may not use.
    pub fn scenarios(&self) -> Result<Vec<Scenario>, format::Error> {
        let kits = self.manifests()?;
        let retired: Vec<_> = self.each().map(|pack| pack.retired).collect();
        let catalog = Catalog {
            kits: &kits,
            how: start::HOW,
            what: start::WHAT,
            retired: &retired.join("\n"),
        };
        self.each()
            .flat_map(|pack| pack.scenarios)
            .map(|(id, yaml)| Scenario::parse(id, yaml, &catalog))
            .collect()
    }

    /// The pack that brings this scenario.
    #[must_use]
    pub fn brings(&self, scenario: &str) -> Option<&'static str> {
        let has = |pack: &&Pack| pack.scenarios.iter().any(|(id, _)| *id == scenario);
        self.each().find(|pack| has(pack)).map(|pack| pack.name)
    }

    /// A skill that only a person opens. A door's old name also finds its page.
    pub(crate) fn requested(&self, name: &str) -> Option<&'static Skill> {
        let name = Door::parse(name).map_or(name, |door| door.name());
        self.skills()
            .find(|skill| skill.open != Open::Catalog && skill.name == name)
    }

    /// A kit that an agent can name.
    pub(crate) fn kit(&self, kind: &str) -> Option<&'static Kit> {
        self.kits()
            .find(|kit| kit.kind == kind && !kit.pages.is_empty())
    }
}

fn once<'a>(what: &'static str, names: impl Iterator<Item = &'a str>) -> Result<(), Error> {
    let mut seen = BTreeSet::new();
    for name in names {
        if !seen.insert(name) {
            return Err(Error::Twice(what, name.into()));
        }
    }
    Ok(())
}
