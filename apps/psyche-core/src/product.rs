// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Register the product's own tables with storage. From then on every backup,
//! restore and withdrawal covers them, also while another product is selected.
use crate::{cli::Exit, program::Failure};
use psyche_contract::Contract;
use psyche_storage::products;
use sha2::{Digest, Sha256};
use std::{env, path::Path};
use tokio_postgres::Client;

/// Bring the tables that the `PSYCHE_PRODUCT` folder declares up to date. The
/// bundled preset declares none.
pub async fn migrate(db: &mut Client) -> Result<(), Failure> {
    let Some(folder) = env::var_os("PSYCHE_PRODUCT") else {
        return Ok(());
    };
    let version = env!("CARGO_PKG_VERSION").parse().expect("Cargo version");
    let contract = Contract::for_startup(Path::new(&folder), &version)
        .map_err(|error| Failure::new(Exit::Config, error.to_string()))?;
    // Keep the exact, case-sensitive name distinct within storage's 63-byte
    // identifier limit. Even an empty declaration must match installed history.
    let digest = Sha256::digest(contract.name.as_bytes());
    let id = format!("p_{}", base16ct::lower::encode_string(&digest[..30]));
    products::migrate(db, &id, &contract.schemas)
        .await
        .map_err(|error| {
            Failure::new(
                Exit::Config,
                format!("cannot register the product's tables: {error}"),
            )
        })
}
