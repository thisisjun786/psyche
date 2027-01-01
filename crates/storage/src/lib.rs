#![cfg_attr(not(test), warn(clippy::allow_attributes_without_reason))]

pub mod forge;
pub mod http_client;
pub mod large_files;
pub mod links;
mod memory;
pub mod pg;
pub mod products;
pub mod recovery;
pub mod schema;
#[cfg(unix)]
pub mod server;
#[cfg(unix)]
pub mod transport;
pub mod wal;
