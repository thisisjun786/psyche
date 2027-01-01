// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![cfg(unix)]
#![doc = include_str!("../README.md")]
pub mod checkout;
pub mod github;
pub mod journal;
pub mod landing;
pub mod mirror;
mod run;

/// An HTTP client. reqwest is built without a TLS provider, so install one.
#[allow(
    clippy::disallowed_methods,
    reason = "the provider is installed on the line above"
)]
fn http() -> reqwest::ClientBuilder {
    // Another part of the program can have installed the same one.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    reqwest::Client::builder()
}

/// Whether this can be a part of a repository's address.
fn name(value: &str) -> bool {
    value.len() <= 128
        && value.starts_with(|c: char| c.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && !value.contains("..")
}
