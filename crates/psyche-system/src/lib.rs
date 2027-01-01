// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

// The core slot.
pub use psys_backend as backend;
pub use psys_contract as contract;
pub use psys_fleet as fleet;
pub use psys_kit as kit;
pub use psys_outlets as outlets;
pub use psys_permission as permission;
pub use psys_types as types;

// The engines.
pub use psys_behavior as pieria;
pub use psys_cognition as moirai;
pub use psys_method as larnax;
pub use psys_model as riya;
pub use psys_runtime as icarus;
pub use psys_storage as mnemosyne;
pub use psys_world as clotho;
/// Sees and operates screens.
pub mod theia {
    pub use psys_surface as surface;
    #[cfg(feature = "surface-browser")]
    pub use psys_surface_browser as surface_browser;
}
/// The name of [`clotho`] before Brand v1.1.
pub use psys_world as cradle;

// Icarus keeps its journal through these stores.
pub use psys_record as record;
