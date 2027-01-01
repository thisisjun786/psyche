//! Larnax selects and pins methods for a host-authorized agent. The host owns
//! access to files, test execution, durable records and all run decisions.
//!
//! ```
//! use psys_method::{Asset, Layer, Library, Package, Publisher};
//!
//! let mut methods = Library::default();
//! let request = "tdd";
//! let first = methods.select("code", request)?;
//! let run_record = (first.summary().name.clone(), first.layer(), first.hash());
//! let again = methods.select("code", request)?;
//! assert_eq!(run_record, (request.to_owned(), Layer::Official, again.hash()));
//!
//! let page = b"---\nname: tdd\ndescription: Test a patch\n---\nReproduce the issue.";
//! let files = [("SKILL.md".into(), Asset::from(page.to_vec()))].into();
//! methods.install(Publisher::Team, Package::index("tdd", files)?)?;
//! let next = methods.select("code", request)?;
//! assert_eq!(next.body(), "Reproduce the issue.");
//! assert_ne!(next.hash(), first.hash());
//! # Ok::<(), psys_method::Error>(())
//! ```
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::sync::Arc;

pub mod compose;
pub mod design_map;
pub mod format;
mod harness;
pub mod kit;
mod package;
pub mod start;
use package::normalize;
pub use package::{Asset, Draft, Package, Summary};
use psys_types::Door;

pub type Hash = [u8; 32];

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
    #[error("no such skill or resource")]
    Missing,
    #[error("a skill with this name already exists in this layer")]
    Duplicate,
    #[error("skill content or revision changed")]
    Changed,
    #[error("test results failed or left required cases untested")]
    Unverified,
    #[error("could not read skill")]
    Read(#[from] std::io::Error),
}

/// The source recorded with a run. Learning can never mask a reviewed release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    User,
    Team,
    Official,
    Agent,
}

/// Only the host installs these layers. Official methods come from the build,
/// agent methods from a separate review of an exact revision.
#[derive(Clone, Copy, Debug)]
pub enum Publisher {
    User,
    Team,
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
        format!("Larnax skill {name} ({layer:?}, {hash})\n{}", self.body())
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
const PRECEDENCE: [Layer; 4] = [Layer::User, Layer::Team, Layer::Official, Layer::Agent];

/// Use one library per authorized agent. A help request does not change
/// ownership. A permanent transfer produces independent, unverified files.
pub struct Library {
    published: BTreeMap<String, BTreeMap<Layer, Arc<Package>>>,
    by_domain: BTreeMap<String, BTreeMap<String, History>>,
}

impl Default for Library {
    fn default() -> Self {
        let mut library = Self {
            published: BTreeMap::new(),
            by_domain: BTreeMap::new(),
        };
        for (name, bytes) in [
            ("aim", include_bytes!("../skills/aim/SKILL.md").as_slice()),
            ("tdd", include_bytes!("../skills/tdd/SKILL.md").as_slice()),
        ] {
            let package = Package::builtin(name, bytes);
            library
                .published
                .entry(name.into())
                .or_default()
                .insert(Layer::Official, Arc::new(package));
        }
        library
    }
}

impl Library {
    pub fn install(&mut self, publisher: Publisher, package: Package) -> Result<(), Error> {
        let layer = match publisher {
            Publisher::User => Layer::User,
            Publisher::Team => Layer::Team,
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

    /// Every skill a person can ask for by name, including the bundled ones
    /// that no catalog lists. Show this to people only. A skill whose files
    /// changed or broke since it was indexed is left out.
    pub fn offered(&self, domain: &str) -> Vec<Pinned> {
        self.catalog(domain)
            .into_iter()
            .map(|summary| summary.name.as_str())
            .map(|name| Door::parse(name).map_or(name, |door| door.name()))
            .chain(harness::BUNDLED.iter().map(|skill| skill.name))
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
        let Some(bundled) = harness::find(&name) else {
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
        if let Some((kind, manifest)) = bundled.kit {
            let skills = format::Manifest::parse(kind, manifest)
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
