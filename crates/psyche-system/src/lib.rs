// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
// The example in the guide needs these two parts.
#![cfg_attr(
    all(feature = "behavior", feature = "pack-coding"),
    doc = include_str!("../README.md")
)]
#![cfg_attr(
    not(all(feature = "behavior", feature = "pack-coding")),
    doc = "Psyche in one dependency: the Core Slot, Icarus and the modules you turn on."
)]

// The smallest core: the Core Slot, and Icarus with its journal.
pub use psys_backend as backend;
pub use psys_contract as contract;
pub use psys_kit as kit;
pub use psys_outlets as outlets;
pub use psys_permission as permission;
pub use psys_runtime as icarus;
pub use psys_session_journal as session_journal;
pub use psys_types as types;

// The rest of the kernel.
#[cfg(feature = "git-sync")]
pub use psys_git_sync as git_sync;
#[cfg(feature = "harness")]
pub use psys_harness as daedalus;
#[cfg(feature = "tools")]
/// The file, shell and web tools of Icarus and the protocol of their worker program.
pub use psys_tools as tools;

// The modules.
#[cfg(feature = "behavior")]
pub use psys_behavior as lachesis;
#[cfg(feature = "cognition")]
pub use psys_cognition as atropos;
#[cfg(feature = "corpus")]
/// What is collected to teach models later, beside the ledger.
pub use psys_corpus as corpus;
#[cfg(feature = "embed")]
/// Embedding and reranking models of Rhea on this computer.
pub use psys_embed as embed;
/// With `fleet-ledger` alone, the records of jobs and the rules for them. `fleet` adds
/// the hub, its server, the workers and the SQLite ledger.
#[cfg(feature = "fleet-ledger")]
pub use psys_fleet as phoebe;
#[cfg(feature = "method")]
pub use psys_method as themis;
#[cfg(feature = "model")]
pub use psys_model as rhea;
#[cfg(feature = "model-relay")]
/// Lends the model calls of Rhea to worker computers.
pub use psys_model_relay as model_relay;
#[cfg(feature = "storage")]
pub use psys_storage as mnemosyne;
#[cfg(feature = "world")]
pub use psys_world as clotho;

/// The official packs this core was built with, one for each feature
/// `pack-<name>`. Hand them to `themis::pack::Packs::choose`.
#[cfg(any(feature = "pack-coding", feature = "pack-general"))]
pub mod packs {
    #[cfg(feature = "pack-coding")]
    pub use psys_pack_coding as coding;
    #[cfg(feature = "pack-general")]
    pub use psys_pack_general as general;
}

/// Sees and operates screens, and keeps what a device sees and hears.
#[cfg(any(feature = "capture", feature = "surface"))]
pub mod theia {
    #[cfg(feature = "capture")]
    pub use psys_capture as capture;
    #[cfg(feature = "surface")]
    pub use psys_surface as surface;
    #[cfg(feature = "surface-browser")]
    pub use psys_surface_browser as surface_browser;
    #[cfg(feature = "surface-desktop")]
    pub use psys_surface_desktop as surface_desktop;
}

/// Messages in and out.
#[cfg(any(feature = "channel", feature = "ingest"))]
pub mod tethys {
    #[cfg(feature = "channel")]
    pub use psys_channel as channel;
    #[cfg(feature = "channel-mail")]
    pub use psys_channel_mail as channel_mail;
    #[cfg(feature = "channel-telegram")]
    pub use psys_channel_telegram as channel_telegram;
    #[cfg(feature = "ingest")]
    pub use psys_ingest as ingest;
}

// Runs the programs of Tethys and Theia that come from outside.
#[cfg(feature = "connector-runner")]
pub use psys_connector_runner as connector_runner;

// The stores in PostgreSQL. Each stands at the top under the role of its package.
#[cfg(feature = "capture-pg")]
pub use psys_capture_pg as capture_pg;
#[cfg(feature = "corpus-pg")]
pub use psys_corpus_pg as corpus_pg;
#[cfg(feature = "fleet-pg")]
pub use psys_fleet_pg as fleet_pg;
#[cfg(feature = "ingest-pg")]
pub use psys_ingest_pg as ingest_pg;
#[cfg(feature = "ledger-pg")]
pub use psys_ledger_pg as ledger_pg;
#[cfg(feature = "recall-pg")]
pub use psys_recall_pg as recall_pg;
#[cfg(feature = "session-journal-pg")]
pub use psys_session_journal_pg as session_journal_pg;

// The names of `0.0.1-alpha.1`. They stay until `0.1.0`.
#[cfg(feature = "behavior")]
/// The older name of [`lachesis`].
pub use psys_behavior as pieria;
#[cfg(feature = "cognition")]
/// The older name of [`atropos`].
pub use psys_cognition as moirai;
#[cfg(feature = "fleet-ledger")]
/// The older name of [`phoebe`].
pub use psys_fleet as fleet;
#[cfg(feature = "method")]
/// The older name of [`themis`].
pub use psys_method as larnax;
#[cfg(feature = "model")]
/// The older name of [`rhea`].
pub use psys_model as riya;
/// The older name of [`session_journal`].
pub use psys_session_journal as record;
#[cfg(feature = "world")]
/// The older name of [`clotho`].
pub use psys_world as cradle;
