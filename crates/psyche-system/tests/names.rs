// SPDX-License-Identifier: AGPL-3.0-only
//! Each name opens its package, and each name of `0.0.1-alpha.1` the same one as the new
//! name. A build with fewer features checks the names it has.
use psyche_system as p;
use std::any::TypeId;

fn same<Old: 'static, New: 'static>() {
    assert_eq!(TypeId::of::<Old>(), TypeId::of::<New>());
}

#[test]
fn old_and_new_names_are_the_same_types() {
    same::<p::record::Sessions, p::session_journal::Sessions>();
    #[cfg(feature = "behavior")]
    same::<p::pieria::Invalid, p::lachesis::Invalid>();
    #[cfg(feature = "cognition")]
    same::<p::moirai::mind::engine::Engine, p::atropos::mind::engine::Engine>();
    #[cfg(feature = "method")]
    same::<p::larnax::Library, p::themis::Library>();
    #[cfg(feature = "model")]
    same::<p::riya::Gateway, p::rhea::Gateway>();
    #[cfg(feature = "world")]
    same::<p::cradle::World, p::clotho::World>();
    #[cfg(feature = "fleet")]
    {
        same::<p::fleet::Refusal, p::phoebe::Refusal>();
        // `fleet` still brings the whole of it.
        same::<p::fleet::hub::Hub, p::phoebe::hub::Hub>();
        same::<p::fleet::sqlite::SqliteLedger, p::phoebe::sqlite::SqliteLedger>();
        same::<p::fleet::worker::Worker, p::phoebe::worker::Worker>();
        same::<p::fleet::process::Processes, p::phoebe::process::Processes>();
    }
}

/// One dependency is enough to open the stores that take a pool.
#[cfg(all(feature = "capture-pg", feature = "recall-pg"))]
#[test]
fn a_pool_for_the_stores_needs_no_other_package() {
    use p::mnemosyne::pg::{Config, Pool, pool};
    let address = "host=127.0.0.1 user=postgres dbname=postgres";
    let config: Config = address.parse().unwrap();
    let pool: Pool = pool(&config, 2).unwrap();
    assert_eq!(pool.status().max_size, 2);
    let owner = p::types::Owner::new("harbor", "ann", "mara").unwrap();
    let folder = std::env::temp_dir();
    let files = std::sync::Arc::new(p::mnemosyne::large_files::LargeFiles::built_in(folder));
    // Nothing connects before these are awaited.
    drop(p::capture_pg::PgCapture::open(pool.clone(), &owner, files));
    drop(p::recall_pg::PgView::new(pool, 3));
}

#[cfg(feature = "harness")]
#[test]
fn the_step_machine_is_reachable() {
    same::<p::daedalus::Ledger, psys_harness::Ledger>();
}

#[cfg(feature = "ledger-pg")]
#[test]
fn the_ledger_adapter_is_reachable() {
    same::<p::ledger_pg::PgProjection, psys_ledger_pg::PgProjection>();
}

/// A worker binds these tools and a core lists them without naming another package.
#[cfg(feature = "tools")]
#[test]
fn the_kit_and_the_umbrella_offer_the_same_tools() {
    same::<p::tools::outbound::Outbound, p::kit::outbound::Outbound>();
    let listed = p::tools::tools_for(p::tools::Access::Full);
    let offered = p::kit::hands::tools(p::tools::Access::Full);
    assert!(
        listed
            .iter()
            .all(|tool| offered.iter().any(|o| o.name == tool.name))
    );
    assert!(listed.iter().any(|tool| tool.name == "shell"));
}
