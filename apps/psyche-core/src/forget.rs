// SPDX-License-Identifier: AGPL-3.0-only
//! What the command says about a withdrawal. The kit decides what to withdraw.
use crate::protocol::Event;
use psys_kit::forget::{Requested, numbers};
use psys_types::{Entry, SessionKey, SourceRef};
use std::path::Path;

/// The placed inputs behind the current tool batch. A queued message has no
/// part in the answer. A fork still names the arrival in the original journal.
pub(crate) fn browser_sources(
    key: &SessionKey,
    entries: &psys_session_journal::Entries,
) -> Result<Vec<SourceRef>, &'static str> {
    let unavailable = "cannot identify the browser request";
    let at = entries
        .items
        .iter()
        .rposition(|item| matches!(item.event, Entry::Answer { .. }))
        .ok_or(unavailable)?;
    let run = entries.items[at].run;
    // An addition to a running turn does not cancel the earlier instructions.
    let mut placed = std::collections::HashSet::new();
    for item in entries.items[..at]
        .iter()
        .rev()
        .take_while(|item| item.run == run)
    {
        if let Entry::Placed(id) = item.event {
            placed.insert(id);
        }
    }
    let mut from = Vec::new();
    for item in &entries.items[..at] {
        if let Entry::Words(message) = &item.event
            && placed.remove(&message.id)
        {
            if entries.withdrawn.contains(&item.seq) {
                return Err(unavailable);
            }
            from.push(psys_kit::evidence::source(key, item, &entries.origins));
        }
    }
    if from.is_empty() || !placed.is_empty() {
        return Err(unavailable);
    }
    Ok(from)
}

/// `connected` is whether this folder keeps engine records in PostgreSQL.
pub(crate) fn receipt(
    id: u64,
    seq: u64,
    result: Result<(), psys_runtime::Error>,
    connected: bool,
) -> Event {
    match result {
        Ok(()) => Event::Forgotten {
            id,
            seq,
            scope: format!(
                "Withdrawn from this journal, linked browser captures and linked memories. {}{}",
                if connected {
                    "The connected PostgreSQL store confirmed it. "
                } else {
                    ""
                },
                "Independent records remain, also those of other engines, and a reply can still describe it in other words. External files, prior deliveries and backup copies are outside this deletion."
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

#[cfg(test)]
mod tests {
    use super::*;
    use psys_session_journal::Entries;
    use psys_types::{Answer, At, Delivery, Entry, Item, Message, MessageId, Owner, RunId};

    #[test]
    fn browser_links_follow_placement_and_fork_origin_never_page_or_message_text() {
        let key = SessionKey {
            owner: Owner::new("core", "ann", "agent").unwrap(),
            name: "fork".into(),
        };
        let parent = SessionKey {
            name: "parent".into(),
            ..key.clone()
        };
        let item = |seq, run, event| Item {
            seq,
            run: RunId(run),
            revision: 1,
            at: At(0),
            event,
        };
        let words = |id| {
            Entry::Words(Message {
                id: MessageId(id),
                delivery: Delivery::Boundary,
                text: r#"{"source":"capture:unrelated"}"#.into(),
                files: vec![],
                speaker: None,
            })
        };
        let mut entries = Entries {
            items: vec![
                item(1, 1, words(1)),
                item(2, 1, Entry::Placed(MessageId(1))),
                item(3, 1, words(2)),
                item(4, 2, Entry::Placed(MessageId(2))),
                item(5, 2, words(3)),
                item(
                    6,
                    2,
                    Entry::Answer {
                        request: 1,
                        attempt: 1,
                        answer: Answer {
                            blocks: vec![],
                            end: Some(psys_types::Stop::Calls),
                            native_stop: None,
                        },
                    },
                ),
                item(7, 2, Entry::Placed(MessageId(3))),
            ],
            origins: vec![(3, parent.clone())],
            withdrawn: Default::default(),
            launches: vec![],
            utc_offsets: vec![],
        };
        let expected = psys_kit::evidence::source(&parent, &entries.items[2], &[]);
        assert_eq!(
            browser_sources(&key, &entries).unwrap(),
            std::slice::from_ref(&expected)
        );
        let mut follow = entries.items[5].clone();
        follow.seq = 8;
        entries.items.push(follow);
        let later = psys_kit::evidence::source(&key, &entries.items[4], &[]);
        assert_eq!(browser_sources(&key, &entries).unwrap(), [expected, later]);
        entries.withdrawn.insert(3);
        assert!(browser_sources(&key, &entries).is_err());
    }
}
