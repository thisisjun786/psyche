//! Themis selects and pins methods for a host-authorized agent. The host owns
//! access to files, test execution, durable records and all run decisions.
//! Methods come from the [packs](pack) a product chooses and from its own files.
//!
//! ```
//! use psys_method::{Asset, Layer, Library, Package, Publisher};
//!
//! // Without a pack there is no method.
//! let mut methods = Library::default();
//! assert!(methods.catalog("code").is_empty());
//!
//! let page = b"---\nname: tdd\ndescription: Test a patch\n---\nReproduce the issue.";
//! let files = [("SKILL.md".into(), Asset::from(page.to_vec()))].into();
//! methods.install(Publisher::Team, Package::index("tdd", files)?)?;
//! let pin = methods.select("code", "tdd")?;
//! assert_eq!(pin.body(), "Reproduce the issue.");
//! let run_record = (pin.summary().name.clone(), pin.layer(), pin.hash());
//! let again = methods.select("code", "tdd")?;
//! assert_eq!(run_record, ("tdd".to_owned(), Layer::Team, again.hash()));
//! # Ok::<(), psys_method::Error>(())
//! ```
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::sync::Arc;

pub mod compose;
pub mod format;
pub mod kit;
pub mod pack;
mod package;
pub mod start;
pub mod studio;
use pack::{Open, Packs};
use package::normalize;
pub use package::{Asset, Draft, Package, Summary};
use psys_outlets::envelope::Step;
use psys_types::Door;

pub type Hash = [u8; 32];

/// The file of a method that lists its steps, if it has any.
pub const STEPS: &str = "steps.yaml";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid skill {0}")]
    Invalid(&'static str),
    /// A name in a registration that no reviewed part carries.
    #[error("unknown {0} {1:?}")]
    Unknown(&'static str, String),
    /// A kit that an agent declares cannot be used as written.
    #[error("kit {0:?} {1}")]
    Kit(String, &'static str),
    /// Two chosen packs carry the same name, or one pack was chosen twice.
    #[error("{0} {1:?} comes twice")]
    Twice(&'static str, String),
    #[error("no such skill or resource")]
    Missing,
    #[error("a skill with this name already exists in this layer")]
    Duplicate,
    #[error("skill content or revision changed")]
    Changed,
    #[error("test results failed or left required cases untested")]
    Unverified,
    /// The steps of a method cannot be used as written.
    #[error("{STEPS}: {0}")]
    Steps(#[from] format::Error),
    #[error("could not read skill")]
    Read(#[from] std::io::Error),
}

/// The source recorded with a run. Learning can never mask a reviewed release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    User,
    Team,
    /// What the product itself brings.
    Product,
    Official,
    Agent,
}

/// Only the host installs these layers. Official methods come from the build,
/// agent methods from a separate review of an exact revision.
#[derive(Clone, Copy, Debug)]
pub enum Publisher {
    User,
    Team,
    Product,
}

/// Host evidence from real cases in one domain, bound to the tested bytes.
/// Case IDs identify examples, not attempts. A true result means it passed.
pub struct Trial<'a> {
    pub domain: &'a str,
    pub hash: Hash,
    pub cases: &'a [(&'a str, bool)],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Temporary,
    Reassigned,
}

/// Directory and document chosen for the host. The model sees only Summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Location<'a> {
    pub layer: Layer,
    pub folder: &'a str,
    pub document: &'static str,
}

/// The host records the name, layer and hash with the run. An existing pin
/// continues to refer to its original body across promotion and rollback.
pub struct Pinned {
    domain: String,
    revision: Draft,
    layer: Layer,
    shadowed: Vec<Layer>,
}

impl Pinned {
    pub fn domain(&self) -> &str {
        &self.domain
    }

    pub fn summary(&self) -> &Summary {
        self.revision.summary()
    }

    pub fn body(&self) -> &str {
        self.revision.body()
    }

    pub fn hash(&self) -> Hash {
        self.revision.hash()
    }

    pub fn resource(&self, path: &str) -> Result<Vec<u8>, Error> {
        self.revision.resource(path)
    }

    /// The steps in [`STEPS`], checked, or none when the method has no such file.
    /// They belong to this pin: another wording of them has another hash.
    ///
    /// # Errors
    /// The file changed, or a step is not valid. The error names it.
    pub fn steps(&self) -> Result<Vec<Step>, Error> {
        let page = match self.resource(STEPS) {
            Err(Error::Missing) => return Ok(Vec::new()),
            page => page?,
        };
        let page = String::from_utf8(page).map_err(|_| Error::Invalid("steps encoding"))?;
        Ok(format::steps(&page)?)
    }

    pub fn layer(&self) -> Layer {
        self.layer
    }

    pub fn shadowed(&self) -> &[Layer] {
        &self.shadowed
    }

    /// The exact text a host records and gives to the model.
    pub fn instructions(&self) -> String {
        use std::fmt::Write as _;
        let mut hash = String::new();
        for byte in self.hash() {
            let _ = write!(hash, "{byte:02x}");
        }
        let (name, layer) = (&self.summary().name, self.layer);
        format!("Themis skill {name} ({layer:?}, {hash})\n{}", self.body())
    }

    /// The folder's name as the host gave it. It can be written differently
    /// from the name of the skill.
    pub fn folder(&self) -> &str {
        &self.revision.package.folder
    }

    pub fn preferred_uppercase(&self) -> bool {
        self.revision.package.preferred_uppercase
    }
}

#[derive(Default)]
struct History {
    // Retain just the hash after withdrawal. Other pinned runs can still
    // report a different regression against the same former revision.
    published: BTreeSet<Hash>,
    required: BTreeSet<String>,
    approved: Vec<(Hash, Arc<Package>)>,
}

/// Highest first. A user's own method always wins, and learning can never
/// supersede a reviewed release.
const PRECEDENCE: [Layer; 5] = [
    Layer::User,
    Layer::Team,
    Layer::Product,
    Layer::Official,
    Layer::Agent,
];

/// Use one library per authorized agent. A help request does not change
/// ownership. A permanent transfer produces independent, unverified files.
/// The default has no pack and is empty.
#[derive(Default)]
pub struct Library {
    packs: Packs,
    published: BTreeMap<String, BTreeMap<Layer, Arc<Package>>>,
    by_domain: BTreeMap<String, BTreeMap<String, History>>,
}

impl Library {
    /// The release of the chosen packs, before anything is installed or learned.
    ///
    /// # Errors
    /// Fails if a catalog skill of a pack is not a valid package.
    pub fn new(packs: &Packs) -> Result<Self, Error> {
        let mut library = Self {
            packs: packs.clone(),
            ..Self::default()
        };
        for skill in packs.skills().filter(|skill| skill.open == Open::Catalog) {
            let package = Arc::new(Package::released(skill)?);
            library
                .published
                .entry(package.summary.name.clone())
                .or_default()
                .insert(Layer::Official, package);
        }
        Ok(library)
    }

    pub fn install(&mut self, publisher: Publisher, package: Package) -> Result<(), Error> {
        let layer = match publisher {
            Publisher::User => Layer::User,
            Publisher::Team => Layer::Team,
            Publisher::Product => Layer::Product,
        };
        let sources = self
            .published
            .entry(package.summary.name.clone())
            .or_default();
        match sources.entry(layer) {
            Entry::Vacant(slot) => {
                slot.insert(Arc::new(package));
                Ok(())
            }
            Entry::Occupied(_) => Err(Error::Duplicate),
        }
    }

    fn learned(&self, domain: &str, name: &str) -> Option<&Arc<Package>> {
        let history = self.by_domain.get(domain)?.get(name)?;
        history.approved.last().map(|(_, package)| package)
    }

    fn candidates(&self, domain: &str, name: &str) -> impl Iterator<Item = (Layer, &Arc<Package>)> {
        let published = self.published.get(name);
        let learned = self.learned(domain, name);
        PRECEDENCE.into_iter().filter_map(move |layer| {
            let package = match layer {
                Layer::Agent => learned?,
                _ => published?.get(&layer)?,
            };
            Some((layer, package))
        })
    }

    pub fn catalog(&self, domain: &str) -> Vec<&Summary> {
        let learned = self
            .by_domain
            .get(domain)
            .into_iter()
            .flat_map(|skills| skills.keys());
        self.published
            .keys()
            .chain(learned)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter_map(|name| {
                self.candidates(domain, name)
                    .next()
                    .map(|(_, p)| &p.summary)
            })
            .collect()
    }

    /// Every skill a person can ask for by name, including those of a pack
    /// that no catalog lists. Show this to people only. A skill whose files
    /// changed or broke since it was indexed is left out.
    pub fn offered(&self, domain: &str) -> Vec<Pinned> {
        self.catalog(domain)
            .into_iter()
            .map(|summary| summary.name.as_str())
            .map(|name| Door::parse(name).map_or(name, |door| door.name()))
            .chain(
                self.packs
                    .skills()
                    .filter(|skill| skill.open != Open::Catalog)
                    .map(|skill| skill.name),
            )
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter_map(|name| self.on_request(domain, name).ok())
            .collect()
    }

    pub fn locate(&self, domain: &str, name: &str) -> Option<Location<'_>> {
        let (layer, package) = self.candidates(domain, &normalize(name)).next()?;
        Some(Location {
            layer,
            folder: &package.folder,
            document: package.document,
        })
    }

    /// The host received a name directly from the person. Never use this
    /// entry point for model-proposed calls or text found in a document. A
    /// layer the host places above the release also replaces these skills. A
    /// door opens by either of its names, and a replacement may carry either.
    /// On the same layer the current name wins over the old one.
    pub fn on_request(&self, domain: &str, name: &str) -> Result<Pinned, Error> {
        let mut name = normalize(name);
        if let Some(door) = Door::parse(&name) {
            let rank = |name| {
                let layers = self.published.get(name)?;
                PRECEDENCE.iter().position(|l| layers.contains_key(l))
            };
            let names = [door.name(), door.old_name()];
            let best = names
                .into_iter()
                .min_by_key(|name| rank(*name).unwrap_or(PRECEDENCE.len()));
            name = best.unwrap_or(door.name()).into();
        }
        let Some(bundled) = self.packs.requested(&name) else {
            return self.select(domain, &name);
        };
        if domain.trim().is_empty() {
            return Err(Error::Missing);
        }
        let rank = |layer| PRECEDENCE.iter().position(|l| *l == layer);
        let release = rank(Layer::Official);
        let (above, below): (Vec<_>, Vec<_>) = self
            .candidates(domain, &name)
            .map(|(layer, _)| layer)
            .partition(|layer| rank(*layer) < release);
        if !above.is_empty() {
            let mut pinned = self.select(domain, &name)?;
            pinned.shadowed.insert(above.len() - 1, Layer::Official);
            return Ok(pinned);
        }
        if let Open::OnRequestFrom(kind) = bundled.open {
            let kit = self.packs.kits().find(|kit| kit.kind == kind);
            let kit = kit.ok_or_else(|| Error::Unknown("kit", kind.into()))?;
            let skills = format::Manifest::parse(kind, kit.manifest)
                .map_err(|_| Error::Invalid("bundled kit"))?
                .skills;
            let mut offered = skills.entry.iter().chain(&skills.on_request);
            if !offered.any(|skill| *skill == name) {
                return Err(Error::Missing);
            }
        }
        Ok(Pinned {
            domain: domain.into(),
            revision: Package::requested(bundled)?,
            layer: Layer::Official,
            shadowed: below,
        })
    }

    pub fn select(&self, domain: &str, name: &str) -> Result<Pinned, Error> {
        if domain.trim().is_empty() {
            return Err(Error::Invalid("domain"));
        }
        let name = normalize(name);
        let mut candidates = self.candidates(domain, &name);
        let (layer, package) = candidates.next().ok_or(Error::Missing)?;
        Ok(Pinned {
            domain: domain.into(),
            revision: Arc::clone(package).load()?,
            layer,
            shadowed: candidates.map(|(layer, _)| layer).collect(),
        })
    }

    /// Record a complete test round. Failed cases become mandatory regressions.
    /// A failed revision cannot be restored by a later rollback.
    pub fn review(&mut self, draft: &Draft, trial: Trial<'_>) -> Result<(), Error> {
        if draft.hash() != trial.hash {
            return Err(Error::Changed);
        }
        if trial.domain.trim().is_empty() || trial.cases.is_empty() {
            return Err(Error::Unverified);
        }
        let mut seen = BTreeSet::new();
        for &(case, _) in trial.cases {
            if case.trim().is_empty() || !seen.insert(case) {
                return Err(Error::Unverified);
            }
        }
        let history = self
            .by_domain
            .entry(trial.domain.into())
            .or_default()
            .entry(draft.summary().name.clone())
            .or_default();
        if trial.cases.iter().any(|&(_, passed)| !passed) {
            history.approved.retain(|(hash, _)| *hash != trial.hash);
            for &(case, passed) in trial.cases {
                if !passed {
                    history.required.insert(case.into());
                }
            }
            return Err(Error::Unverified);
        }
        if history
            .required
            .iter()
            .any(|case| !seen.contains(case.as_str()))
        {
            return Err(Error::Unverified);
        }
        history.required.extend(seen.into_iter().map(String::from));
        history.published.insert(trial.hash);
        history.approved.retain(|(hash, _)| *hash != trial.hash);
        history
            .approved
            .push((trial.hash, Arc::clone(&draft.package)));
        Ok(())
    }

    /// Retract only the reported revision in this domain. A delayed report
    /// must never withdraw a newer revision.
    pub fn withdraw(
        &mut self,
        domain: &str,
        name: &str,
        hash: Hash,
        case: &str,
    ) -> Result<(), Error> {
        if case.trim().is_empty() {
            return Err(Error::Invalid("case"));
        }
        let history = self
            .by_domain
            .get_mut(domain)
            .and_then(|skills| skills.get_mut(&normalize(name)))
            .ok_or(Error::Missing)?;
        if !history.published.contains(&hash) {
            return Err(Error::Changed);
        }
        history.approved.retain(|(approved, _)| *approved != hash);
        history.required.insert(case.into());
        Ok(())
    }

    pub fn handoff(
        &self,
        domain: &str,
        change: Change,
        names: &[&str],
    ) -> Result<BTreeMap<String, BTreeMap<String, Vec<u8>>>, Error> {
        let mut copies = BTreeMap::new();
        if change == Change::Reassigned {
            for name in names {
                let name = normalize(name);
                let package = self.learned(domain, &name).ok_or(Error::Missing)?;
                copies.insert(name, package.copy_files()?);
            }
        }
        Ok(copies)
    }
}
