// SPDX-License-Identifier: AGPL-3.0-only
//! What a run shows to a service beside the hub.
use crate::key::Digest;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

/// Shows that its bearer belongs to one run. The worker makes it from its own
/// key, so a new key or the end of the run ends it, and the hub stores nothing.
/// Nobody can derive the key from it or speak for the worker with it.
pub(crate) struct Pass {
    pub node: String,
    pub job: String,
    pub epoch: u64,
    seal: Vec<u8>,
}

impl Pass {
    fn mac(key: &Digest, node: &str, job: &str, epoch: u64) -> Option<Hmac<Sha256>> {
        // Both sides know this digest, and only the worker knows the key itself.
        let mut mac = Hmac::<Sha256>::new_from_slice(key.text().as_bytes()).ok()?;
        for part in ["psyche fleet run", node, job] {
            mac.update(&(part.len() as u64).to_be_bytes());
            mac.update(part.as_bytes());
        }
        mac.update(&epoch.to_be_bytes());
        Some(mac)
    }

    /// The pass as one word. `None` only if the key cannot be used.
    pub fn seal(key: &Digest, node: &str, job: &str, epoch: u64) -> Option<String> {
        let seal = Self::mac(key, node, job, epoch)?.finalize().into_bytes();
        let hex = base16ct::lower::encode_string;
        Some(format!(
            "{node}.{epoch}.{}.{}",
            hex(job.as_bytes()),
            hex(&seal)
        ))
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let (node, epoch, job, seal) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        let bytes = |hex: &str| base16ct::lower::decode_vec(hex).ok();
        let pass = Self {
            node: node.into(),
            epoch: epoch.parse().ok()?,
            job: String::from_utf8(bytes(job)?).ok()?,
            seal: bytes(seal)?,
        };
        parts.next().is_none().then_some(pass)
    }

    pub fn fits(&self, key: &Digest) -> bool {
        Self::mac(key, &self.node, &self.job, self.epoch)
            .is_some_and(|mac| mac.verify_slice(&self.seal).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::Secret;

    #[test]
    fn a_pass_fits_one_run_and_one_key() {
        let (key, other) = (Secret::fresh().unwrap(), Secret::fresh().unwrap());
        let text = Pass::seal(&key.digest(), "node-1", "build 1.ü", 2).unwrap();
        assert!(!text.contains(key.reveal()) && !text.contains(key.digest().text()));
        let pass = Pass::parse(&text).unwrap();
        assert_eq!((pass.job.as_str(), pass.epoch), ("build 1.ü", 2));
        assert!(pass.fits(&key.digest()) && !pass.fits(&other.digest()));
        for forged in [
            text.replacen("node-1", "node-2", 1),
            text.replacen(".2.", ".3.", 1),
            text[..text.len() - 2].to_owned(),
        ] {
            let forged = Pass::parse(&forged).unwrap();
            assert!(!forged.fits(&key.digest()));
        }
        assert!(Pass::parse(&format!("{text}.00")).is_none());
        assert!(Pass::parse("node-1.key").is_none());
    }
}
