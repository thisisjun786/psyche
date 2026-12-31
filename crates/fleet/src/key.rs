// SPDX-License-Identifier: AGPL-3.0-only
//! Secrets that machines hold, and the digests the hub keeps of them.
use crate::Error;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::fmt;

fn random<const N: usize>() -> Result<String, Error> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes)
        .map_err(|_| Error::Store("secure randomness is unavailable".into()))?;
    Ok(base16ct::lower::encode_string(&bytes))
}

/// A short random name for a node, an invitation or a job.
///
/// # Errors
/// Fails if the system has no secure randomness.
pub fn fresh_id(prefix: &str) -> Result<String, Error> {
    Ok(format!("{prefix}-{}", random::<8>()?))
}

/// 256 random bits. Only the machine that uses it holds the value.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    /// # Errors
    /// Fails if the system has no secure randomness.
    pub fn fresh() -> Result<Self, Error> {
        random::<32>().map(Self)
    }

    #[must_use]
    pub fn from_text(text: &str) -> Self {
        Self(text.into())
    }

    /// The value itself, for the one place that sends or stores it.
    #[must_use]
    pub fn reveal(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn digest(&self) -> Digest {
        Digest(base16ct::lower::encode_string(&Sha256::digest(
            self.0.as_bytes(),
        )))
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// The SHA-256 of a [`Secret`]. A secret has 256 random bits, so the digest
/// cannot be reversed by guessing and needs no salt.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Digest(String);

impl Digest {
    pub(crate) fn valid(&self) -> bool {
        self.0.len() == 64 && self.0.bytes().all(|b| b.is_ascii_hexdigit())
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Digest(..)")
    }
}

/// What a person carries to the new worker once: the invitation's name and its
/// secret, as one word.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub invite: String,
    pub secret: Secret,
}

impl Token {
    #[must_use]
    pub fn reveal(&self) -> String {
        format!("{}.{}", self.invite, self.secret.reveal())
    }

    /// `None` unless the text has the form of a token.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (invite, secret) = text.trim().split_once('.')?;
        (!invite.is_empty() && !secret.is_empty()).then(|| Self {
            invite: invite.into(),
            secret: Secret::from_text(secret),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_never_shows_itself() {
        let secret = Secret::fresh().unwrap();
        let token = Token {
            invite: "invite-1".into(),
            secret: secret.clone(),
        };
        for shown in [
            format!("{secret:?}"),
            format!("{token:?}"),
            format!("{:?}", secret.digest()),
            serde_json::to_string(&secret.digest()).unwrap(),
        ] {
            assert!(!shown.contains(secret.reveal()), "{shown}");
        }
        assert_eq!(Token::parse(&token.reveal()), Some(token));
        assert_eq!(Token::parse("invite-1"), None);
    }
}
