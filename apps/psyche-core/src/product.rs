// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Register the product's own tables with storage. From then on every backup,
//! restore and withdrawal covers them, also while another product is selected.
use crate::{cli::Exit, program::Failure};
use psyche_contract::Contract;
use psyche_storage::products;
use std::{env, path::Path};
use tokio_postgres::Client;

/// Bring the tables that the `PSYCHE_PRODUCT` folder declares up to date. The
/// bundled preset declares none. The product's name in lowercase is its ID.
pub async fn migrate(db: &mut Client) -> Result<(), Failure> {
    let Some(folder) = env::var_os("PSYCHE_PRODUCT") else {
        return Ok(());
    };
    let version = env!("CARGO_PKG_VERSION").parse().expect("Cargo version");
    let contract = Contract::for_startup(Path::new(&folder), &version)
        .map_err(|error| Failure::new(Exit::Config, error.to_string()))?;
    if contract.schemas.is_empty() {
        return Ok(());
    }
    let id = contract.name.to_ascii_lowercase();
    products::migrate(db, &id, &contract.schemas)
        .await
        .map_err(|error| {
            Failure::new(
                Exit::Config,
                format!("cannot register the product's tables: {error}"),
            )
        })
}
