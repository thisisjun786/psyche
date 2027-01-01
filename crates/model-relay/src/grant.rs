// SPDX-License-Identifier: AGPL-3.0-only
//! Worker tokens. A token is 256 random bits, shown once. The hub keeps only
//! its SHA-256, which is also the name of the file that says what it allows.
//!
//! Each request reads that file again. A token that another process of this
//! computer revokes therefore stops working without a restart.
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const PREFIX: &str = "psyhub_";
/// No token lives longer than this.
pub const LONGEST_HOURS: u64 = 7 * 24;

/// What one worker may do during one run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub worker: String,
    pub run: String,
    pub models: Vec<String>,
    /// API key routes by name, subscription accounts as `provider/account`.
    pub accounts: Vec<String>,
    /// The most tokens of model usage, prompt and answer together, if the owner set a cap.
    /// Without one nothing is reserved or refused for tokens. The ledger counts them either way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    pub max_concurrent: usize,
    pub expires_at_ms: u64,
}

#[derive(Serialize, Deserialize)]
struct Kept {
    grant: Grant,
    revoked: bool,
}

/// The digest of a token. It names the token in lists and records.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TokenId(String);

impl TokenId {
    /// Also for a host that checks tokens itself. Any text that names one
    /// token alone will do.
    #[must_use]
    pub fn of(token: &str) -> Self {
        Self(base16ct::lower::encode_string(&Sha256::digest(token)))
    }

    /// Enough of the digest to tell tokens apart.
    #[must_use]
    pub fn short(&self) -> &str {
        &self.0[..12]
    }
}

/// A new token. It has no `Debug`, and this is the only copy.
pub struct Issued {
    pub token: String,
    pub id: TokenId,
}

/// One token in a list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub id: TokenId,
    pub grant: Grant,
    pub revoked: bool,
}

pub(crate) fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    u64::try_from(since.unwrap_or_default().as_millis()).unwrap_or(u64::MAX)
}

/// A public label: 1 to 64 letters, digits, dots, hyphens or underscores.
#[must_use]
pub fn label(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// Only the owner of the hub may read its folder.
pub(crate) fn private_folder(folder: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(folder)
}

/// Every token this hub issued.
#[derive(Clone)]
pub struct Grants {
    folder: PathBuf,
}

impl Grants {
    /// # Errors
    /// Fails if the private folder cannot be created.
    pub fn open(state: &Path) -> io::Result<Self> {
        let folder = state.join("tokens");
        private_folder(state)?;
        private_folder(&folder)?;
        Ok(Self { folder })
    }

    fn file(&self, id: &TokenId) -> PathBuf {
        self.folder.join(format!("{}.json", id.0))
    }

    fn read(&self, id: &TokenId) -> io::Result<Kept> {
        Ok(serde_json::from_slice(&fs::read(self.file(id))?)?)
    }

    fn write(&self, id: &TokenId, kept: &Kept) -> io::Result<()> {
        // A temporary file is readable only by its owner.
        let mut file = tempfile::NamedTempFile::new_in(&self.folder)?;
        file.write_all(&serde_json::to_vec(kept)?)?;
        file.as_file().sync_all()?;
        file.persist(self.file(id))?;
        Ok(())
    }

    /// Make a token for one worker and one run.
    ///
    /// # Errors
    /// Fails for an invalid grant, or if it cannot be stored.
    pub fn issue(&self, grant: Grant) -> io::Result<Issued> {
        let invalid = |why| Err(io::Error::new(io::ErrorKind::InvalidInput, why));
        if !label(&grant.worker) || !label(&grant.run) {
            return invalid(
                "worker and run take 1 to 64 letters, digits, dots, hyphens or underscores",
            );
        }
        if grant.models.is_empty() || grant.accounts.is_empty() {
            return invalid("name at least one model and one account");
        }
        if grant.max_tokens == Some(0) || grant.max_concurrent == 0 {
            return invalid("budget and concurrency must be at least 1");
        }
        let now = now_ms();
        if grant.expires_at_ms <= now || grant.expires_at_ms > now + LONGEST_HOURS * 3_600_000 {
            return invalid("a token lives at most 168 hours");
        }
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|_| io::Error::other("no random numbers"))?;
        let token = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
        let id = TokenId::of(&token);
        let revoked = false;
        self.write(&id, &Kept { grant, revoked })?;
        Ok(Issued { token, id })
    }

    /// The grant behind a presented token, unless it expired or was revoked.
    #[must_use]
    pub fn find(&self, token: &str) -> Option<(TokenId, Grant)> {
        let id = TokenId::of(token);
        let kept = self.read(&id).ok()?;
        (!kept.revoked && kept.grant.expires_at_ms > now_ms()).then_some((id, kept.grant))
    }

    /// Whether running work of this token may go on. Expiry only stops new
    /// work, so an answer on its way is not cut off.
    #[must_use]
    pub fn stands(&self, id: &TokenId) -> bool {
        match self.read(id) {
            Ok(kept) => !kept.revoked,
            // A passing read failure is no revocation, a missing file is.
            Err(error) => error.kind() != io::ErrorKind::NotFound,
        }
    }

    /// Revoke the token whose digest starts with `prefix`.
    ///
    /// # Errors
    /// Fails if no token or more than one matches, or if it cannot be stored.
    pub fn revoke(&self, prefix: &str) -> io::Result<TokenId> {
        let mut found = self.list()?;
        found.retain(|one| prefix.len() >= 8 && one.id.0.starts_with(prefix));
        let [one] = found.as_slice() else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "give at least 8 characters that name exactly one token",
            ));
        };
        let kept = Kept {
            grant: one.grant.clone(),
            revoked: true,
        };
        self.write(&one.id, &kept)?;
        Ok(one.id.clone())
    }

    /// # Errors
    /// Fails if the folder cannot be read. A damaged file is left out.
    pub fn list(&self) -> io::Result<Vec<Listed>> {
        let mut listed = Vec::new();
        for entry in fs::read_dir(&self.folder)? {
            let name = entry?.file_name();
            let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
                continue;
            };
            let id = TokenId(id.to_owned());
            if id.0.len() == 64
                && let Ok(Kept { grant, revoked }) = self.read(&id)
            {
                listed.push(Listed { id, grant, revoked });
            }
        }
        listed.sort_by(|a, b| {
            let key = |one: &Listed| (one.grant.worker.clone(), one.grant.expires_at_ms);
            key(a).cmp(&key(b)).then_with(|| a.id.cmp(&b.id))
        });
        Ok(listed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(expires_at_ms: u64) -> Grant {
        Grant {
            worker: "build".into(),
            run: "r1".into(),
            models: vec!["m".into()],
            accounts: vec!["a".into()],
            max_tokens: None,
            max_concurrent: 1,
            expires_at_ms,
        }
    }

    #[test]
    fn only_a_digest_of_the_token_reaches_the_disk() {
        let home = tempfile::tempdir().unwrap();
        let grants = Grants::open(home.path()).unwrap();
        let issued = grants.issue(grant(now_ms() + 60_000)).unwrap();
        assert_eq!(issued.token.len(), PREFIX.len() + 43);
        assert_eq!(grants.find(&issued.token).unwrap().0, issued.id);
        let secret = &issued.token[PREFIX.len()..];
        for entry in fs::read_dir(home.path().join("tokens")).unwrap() {
            let path = entry.unwrap().path();
            assert!(!path.to_str().unwrap().contains(secret));
            assert!(!fs::read_to_string(&path).unwrap().contains(secret));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(&path).unwrap().permissions().mode();
                assert_eq!(mode & 0o077, 0);
            }
        }
        assert!(grants.find("psyhub_other").is_none());
    }

    #[test]
    fn a_grant_stored_with_a_cap_keeps_it_and_a_new_one_has_none() {
        let home = tempfile::tempdir().unwrap();
        let grants = Grants::open(home.path()).unwrap();
        let end = now_ms() + 60_000;
        // As every earlier version wrote it.
        let id = TokenId::of("earlier");
        let earlier = format!(
            r#"{{"grant":{{"worker":"build","run":"r1","models":["m"],"accounts":["a"],"max_tokens":1000000,"max_concurrent":4,"expires_at_ms":{end}}},"revoked":false}}"#
        );
        fs::write(grants.file(&id), earlier).unwrap();
        let (_, found) = grants.find("earlier").unwrap();
        assert_eq!(found.max_tokens, Some(1_000_000));

        let open = grants.issue(grant(end)).unwrap();
        assert_eq!(grants.find(&open.token).unwrap().1.max_tokens, None);
        let mut nothing = grant(end);
        nothing.max_tokens = Some(0);
        assert!(grants.issue(nothing).is_err());
    }

    #[test]
    fn a_token_ends_when_it_expires_or_is_revoked_elsewhere() {
        let home = tempfile::tempdir().unwrap();
        let grants = Grants::open(home.path()).unwrap();
        let short = grants.issue(grant(now_ms() + 30)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert!(grants.find(&short.token).is_none());
        // Expiry does not cut off an answer that is already on its way.
        assert!(grants.stands(&short.id));

        let issued = grants.issue(grant(now_ms() + 60_000)).unwrap();
        // As `psyche hub revoke` does from its own process.
        let elsewhere = Grants::open(home.path()).unwrap();
        assert!(elsewhere.revoke("abc").is_err());
        elsewhere.revoke(issued.id.short()).unwrap();
        assert!(grants.find(&issued.token).is_none());
        assert!(!grants.stands(&issued.id));
        assert!(grants.issue(grant(now_ms() + 8 * 24 * 3_600_000)).is_err());
    }
}
