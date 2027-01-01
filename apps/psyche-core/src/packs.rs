// SPDX-License-Identifier: AGPL-3.0-only
//! The official packs this core was built with. A product names the ones it
//! uses. Without any, its agents have no methods but the product's own.
use crate::{cli::Exit, program::Failure};
use psys_method::pack::{Pack, Packs};

static BUILT: [&Pack; 2] = [&psys_pack_coding::PACK, &psys_pack_general::PACK];

pub(crate) fn choose(names: &[String]) -> Result<Packs, Failure> {
    Packs::choose(&BUILT, names.iter().map(String::as_str)).map_err(|error| {
        let known = BUILT.map(|pack| pack.name).join(", ");
        Failure::new(
            Exit::Config,
            format!("{error} in product.yaml. This core has these packs: {known}"),
        )
    })
}

/// What to do about a work kit that stands in a pack the product left out.
pub(crate) fn left_out(packs: &Packs, kind: &str) -> Option<String> {
    let pack = BUILT.iter().find(|pack| {
        let mut kits = pack.kits.iter();
        kits.any(|kit| kit.kind == kind && !kit.pages.is_empty())
    })?;
    let missing = !packs.names().any(|name| name == pack.name);
    missing.then(|| {
        format!(
            "the kit {kind:?} is in the pack {0:?}. Add {0} to packs in product.yaml",
            pack.name
        )
    })
}
