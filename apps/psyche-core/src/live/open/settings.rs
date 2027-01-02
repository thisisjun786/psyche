// SPDX-License-Identifier: AGPL-3.0-only
//! What the product and the environment ask for. Nothing is opened yet.
use super::*;
use psys_model::judgment::JudgmentGateway;

pub(super) struct Settings {
    pub declared: Option<crate::declared::Declared>,
    pub spaces: Vec<psys_contract::core::Space>,
    /// The spaces that leave a word in what the model or the person is shown.
    pub watched: Vec<String>,
    pub field_on: bool,
    /// Whether spaces can be opened by talking, and by the judge.
    pub opens_spaces: bool,
    pub finds_issues: bool,
    pub village_on: bool,
    /// Whether the project is checked after a change.
    pub checks: bool,
    pub engines: Vec<String>,
    pub pieria: bool,
    pub moirai: bool,
    pub calls: Calls,
    pub windows: crate::windows::Windows,
    pub recall_chars: Option<usize>,
    pub extract_sources: psys_cognition::mind::engine::ExtractSourceFilter,
    pub dedicated: Option<JudgmentGateway>,
    /// Values that no message may show.
    pub hidden: Vec<String>,
}

pub(super) fn read(product: &Product, options: &Options) -> Result<Settings, Failure> {
    let named = options.engines.as_deref();
    let engines = product.engines(named)?;
    let declared = product.declared(named)?;
    let spaces = match &declared {
        Some(declared) => declared.spaces()?,
        None => vec![],
    };
    let field_on = product.field(named)?;
    let opens_spaces = product.opens_spaces(named)?;
    let finds_issues = product.finds_issues(named)?;
    crate::declared::spaces::check(&spaces, &product.members())?;
    // A village that is off leaves no word in anything the model or the person is shown.
    let village_on = product.village(named)?;
    let mut watched: Vec<_> = spaces.iter().map(|space| space.id.clone()).collect();
    if village_on && watched.iter().all(|id| id != crate::declared::VILLAGE) {
        watched.push(crate::declared::VILLAGE.into());
    }
    let checks =
        crate::project::wanted(switch_set("PSYCHE_PROJECT_CHECK")?, product.owner.product());
    let credentials = config::gateway().map_err(unset)?;
    let calls = Calls::from_env().map_err(unset)?;
    calls.probe().map_err(unset)?;
    let windows = crate::windows::Windows::from_env().map_err(unset)?;
    let recall_chars = std::env::var_os("PSYCHE_RECALL_CHARS");
    let recall_chars = config::recall_chars(recall_chars.as_deref()).map_err(unset)?;
    let extract_sources = std::env::var_os("PSYCHE_EXTRACT_SOURCE_FILTER");
    let extract_sources = config::extract_sources(extract_sources.as_deref()).map_err(unset)?;
    let mut hidden = credentials
        .map(config::Gateway::into_hidden)
        .unwrap_or_default();
    hidden.extend(calls.hidden());
    config::mask_keychain(&mut hidden).map_err(unset)?;
    let dedicated = JudgmentGateway::from_env().map_err(unset)?;
    let keys = [
        dedicated.as_ref().and_then(|gateway| gateway.hidden()),
        crate::stencil::pass().map(crate::stencil::Pass::hidden),
        crate::opengateway::service().map(|service| service.hidden()),
    ];
    let keys = keys.into_iter().flatten();
    hidden.extend(
        keys.filter(|key| config::mask_credential(key))
            .map(str::to_owned),
    );
    let runs = |engine| engines.iter().any(|name| name == engine);
    Ok(Settings {
        pieria: runs("pieria"),
        moirai: runs("moirai"),
        declared,
        spaces,
        watched,
        field_on,
        opens_spaces,
        finds_issues,
        village_on,
        checks,
        engines,
        calls,
        windows,
        recall_chars,
        extract_sources,
        dedicated,
        hidden,
    })
}
