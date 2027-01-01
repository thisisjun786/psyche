// SPDX-License-Identifier: AGPL-3.0-only
use crate::recovery::{Error, Result};

fn invalid() -> Error {
    Error::Mismatch("invalid forge history".into())
}

/// The ID of an object, as Git prints it.
pub(super) fn oid(bytes: &[u8]) -> Result<&str> {
    let id = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let id = std::str::from_utf8(id).map_err(|_| invalid())?;
    if id.len() != 40 || !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(invalid());
    }
    Ok(id)
}
