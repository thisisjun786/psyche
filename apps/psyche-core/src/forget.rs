// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the command says about a withdrawal. The kit decides what to withdraw.
use crate::protocol::Event;
use psyche_kit::forget::{Requested, numbers};
use psyche_types::SessionKey;
use std::path::Path;

/// `connected` is whether this folder keeps engine records in PostgreSQL.
pub(crate) fn receipt(
    id: u64,
    seq: u64,
    result: Result<(), psyche_runtime::Error>,
    connected: bool,
) -> Event {
    match result {
        Ok(()) => Event::Forgotten {
            id,
            seq,
            scope: format!(
                "Withdrawn from this journal and linked memories. {}{}",
                if connected {
                    "The connected PostgreSQL store confirmed it. "
                } else {
                    ""
                },
                "Independent records and world events remain, and a reply can still describe it in other words. External files, prior deliveries and backup copies are outside this deletion."
            ),
        },
        Err(_) => Event::Error {
            id: Some(id),
            run: None,
            code: "withdrawal_unconfirmed".into(),
            cause: format!(
                "Withdrawal of message {seq} was not confirmed. Some work may be pending. \
                 Check /history before retrying. To finish an interrupted deletion offline, \
                 run 'Forget message {seq}' in this session.{}",
                if connected {
                    " A copy may remain in the connected PostgreSQL store until it confirms the withdrawal."
                } else {
                    ""
                }
            ),
        },
    }
}

/// Explain a failed open. Only a folder that was connected to PostgreSQL can
/// have a copy there. A recorded request alone says nothing about one.
pub(crate) fn unreachable(
    cause: String,
    dir: &Path,
    key: Option<&SessionKey>,
    forgetting: bool,
) -> String {
    if !crate::seat::connected(dir) {
        return cause;
    }
    let pending = key
        .and_then(|key| Requested::at(dir, key).list().ok())
        .unwrap_or_default();
    if !forgetting && pending.is_empty() {
        return cause;
    }
    let mut text = cause;
    if forgetting {
        text.push_str(". Nothing was removed and this request was not queued");
    }
    if !pending.is_empty() {
        text.push_str(&format!(
            ". Removal of message {} was requested earlier and is still unverified",
            numbers(&pending)
        ));
    }
    text.push_str(
        ". A copy may remain in the PostgreSQL store this folder used. Its deletion cannot be verified while the store is unreachable. Start that server, set PSYCHE_SEAT_POSTGRES to the same database and repeat 'Forget message N' to verify",
    );
    text
}
