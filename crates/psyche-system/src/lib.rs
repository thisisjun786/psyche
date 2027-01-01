// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

// The core slot.
pub use psys_backend as backend;
pub use psys_contract as contract;
pub use psys_fleet as fleet;
pub use psys_git_sync as git_sync;
pub use psys_kit as kit;
pub use psys_outlets as outlets;
pub use psys_permission as permission;
pub use psys_types as types;

// The modules.
pub use psys_behavior as lachesis;
pub use psys_cognition as atropos;
/// What is collected to teach models later, beside the ledger.
pub use psys_corpus as corpus;
pub use psys_fleet as phoebe;
pub use psys_harness as daedalus;
pub use psys_method as themis;
pub use psys_model as rhea;
pub use psys_runtime as icarus;
pub use psys_storage as mnemosyne;
pub use psys_world as clotho;

/// The official packs this core was built with, one for each feature
/// `pack-<name>`. Hand them to [`themis::pack::Packs::choose`].
#[cfg(any(feature = "pack-coding", feature = "pack-general"))]
pub mod packs {
    #[cfg(feature = "pack-coding")]
    pub use psys_pack_coding as coding;
    #[cfg(feature = "pack-general")]
    pub use psys_pack_general as general;
}

/// Sees and operates screens, and keeps what a device sees and hears.
pub mod theia {
    pub use psys_capture as capture;
    pub use psys_surface as surface;
    #[cfg(feature = "surface-browser")]
    pub use psys_surface_browser as surface_browser;
    #[cfg(feature = "surface-desktop")]
    pub use psys_surface_desktop as surface_desktop;
}

/// Messages in and out.
pub mod tethys {
    pub use psys_channel as channel;
    pub use psys_channel_mail as channel_mail;
    pub use psys_channel_telegram as channel_telegram;
    pub use psys_ingest as ingest;
}

// Runs the programs of Tethys and Theia that come from outside.
pub use psys_connector_runner as connector_runner;

// The stores: the journal of Icarus, and it, the one ledger and the hub's in PostgreSQL.
pub use psys_fleet_pg as fleet_pg;
pub use psys_ledger_pg as ledger_pg;
pub use psys_session_journal as session_journal;
pub use psys_session_journal_pg as session_journal_pg;

// The names of `0.0.1-alpha.1`. They stay until `0.1.0`.
/// The older name of [`lachesis`].
pub use psys_behavior as pieria;
/// The older name of [`atropos`].
pub use psys_cognition as moirai;
/// The older name of [`themis`].
pub use psys_method as larnax;
/// The older name of [`rhea`].
pub use psys_model as riya;
/// The older name of [`session_journal`].
pub use psys_session_journal as record;
/// The older name of [`clotho`].
pub use psys_world as cradle;
