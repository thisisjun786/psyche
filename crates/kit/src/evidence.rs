// SPDX-License-Identifier: AGPL-3.0-only
//! Recover the same memory evidence at launch and after a lost worker.
use psys_outlets::past::{By, Line, What};
use psys_types::{
    Act, Block, Call, Entry, Item, RunId, SessionKey, SourceRef, Stop, events::Event,
};
use std::collections::{BTreeSet, HashMap};

pub fn resolve(
    items: &[Item],
    offsets: &[Option<i32>],
    origins: &[(u64, SessionKey)],
    withdrawn: &BTreeSet<u64>,
    key: &SessionKey,
    run: RunId,
    act: &Act,
) -> Result<(Call, Line), &'static str> {
    let (index, tool, args) =
        proposal(items, run, act).ok_or("missing permission for memory act")?;
    if !matches!(tool, "remember" | "correct") || withdrawn.contains(&items[index].seq) {
        return Err("invalid memory proposal");
    }
    let value: serde_json::Value =
        serde_json::from_str(args).map_err(|_| "invalid memory arguments")?;
    let quote = value["quote"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("missing quote")?;
    let line = supporting_line(
        &items[..index],
        offsets,
        origins,
        withdrawn,
        key,
        run,
        quote,
    )?;
    let call = Call {
        act: *act,
        tool: tool.into(),
        args: args.into(),
    };
    Ok((call, line))
}

/// The recorded call behind an act that was allowed: where its answer stands,
/// its tool and its arguments.
pub(crate) fn proposal<'a>(
    items: &'a [Item],
    run: RunId,
    act: &Act,
) -> Option<(usize, &'a str, &'a str)> {
    // As in runtime's ToolStarted projection, every call counts, including
    // other tools. A new permission revision keeps the same proposal slot.
    let slot = usize::try_from(act.id).ok()?;
    let mut calls = Vec::new();
    let mut kinds = Vec::new();
    for (index, item) in items.iter().enumerate().filter(|(_, i)| i.run == run) {
        match &item.event {
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                for block in &answer.blocks {
                    if let Block::Call { tool, args, .. } = block {
                        calls.push((index, tool.as_str(), args.0.as_str()));
                    }
                }
            }
            Entry::Loop(Event::Called { kinds: batch, .. }) => kinds.extend_from_slice(batch),
            Entry::Loop(Event::Allowed { id, rev }) if (*id, *rev) == (act.id, act.rev) => {
                return calls
                    .get(slot)
                    .copied()
                    .filter(|_| kinds.get(slot) == Some(&act.kind));
            }
            _ => {}
        }
    }
    None
}

fn supporting_line(
    before: &[Item],
    offsets: &[Option<i32>],
    origins: &[(u64, SessionKey)],
    withdrawn: &BTreeSet<u64>,
    key: &SessionKey,
    run: RunId,
    quote: &str,
) -> Result<Line, &'static str> {
    // Message IDs span the session. Placement orders the model's input,
    // but Past identifies each line by the original arrival, even in a fork.
    let mut words = HashMap::new();
    let mut newest = None;
    for item in before {
        match &item.event {
            Entry::Words(m) => {
                words.insert(m.id, (item, m));
            }
            Entry::Placed(id) if item.run == run => {
                if let Some((line, message)) = words.remove(id) {
                    // An unavailable later line could have supplied the quote.
                    // Never substitute an older matching line after withdrawal.
                    if withdrawn.contains(&line.seq) {
                        newest = None;
                    } else if message.text.contains(quote) {
                        newest = Some((line, message));
                    }
                }
            }
            _ => {}
        }
    }
    let (item, message) = newest.ok_or("no placed person message contains the quote")?;
    Ok(Line {
        utc_offset_min: offsets.get(item.seq as usize - 1).copied().flatten(),
        source: source(key, item, origins),
        of: None,
        at: item.at,
        what: What::Said {
            by: By::wrote(message),
            text: message.text.clone(),
        },
    })
}

pub fn source(key: &SessionKey, item: &Item, origins: &[(u64, SessionKey)]) -> SourceRef {
    // The ranges of a nested fork are in order.
    let origin = origins
        .get(origins.partition_point(|(end, _)| *end < item.seq))
        .map_or(key, |(_, session)| session);
    let identity = serde_json::json!({
        "product": origin.owner.product(),
        "person": origin.owner.person(),
        "agent": origin.owner.agent(),
        "name": origin.name,
    });
    SourceRef {
        id: format!("line/{identity}/{}/0", item.seq),
        revision: item.revision,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_of_a_nested_fork_names_the_session_it_came_from() {
        let origins = [(4, key("root")), (4, key("empty")), (9, key("middle"))];
        for (seq, name) in [
            (1, "root"),
            (4, "root"),
            (5, "middle"),
            (9, "middle"),
            (10, "own"),
        ] {
            let line = source(&key("own"), &words(seq, 1, "a"), &origins);
            assert!(
                line.id.contains(&format!("\"name\":\"{name}\"")),
                "{seq} {}",
                line.id
            );
        }
    }
    use psys_types::{Answer, At, Delivery, Json, Kind, Message, MessageId, Owner};

    const ACT: Act = Act {
        id: 1,
        rev: 2,
        kind: Kind::Outward,
    };
    const ARGS: &str = r#"{"id":[7,0], "quote":"Thursday"}"#;

    fn key(name: &str) -> SessionKey {
        SessionKey {
            owner: Owner::new("p", "u", "a").unwrap(),
            name: name.into(),
        }
    }

    fn item(seq: u64, run: u64, event: Entry) -> Item {
        Item {
            seq,
            run: RunId(run),
            revision: 3,
            at: At(100 + seq),
            event,
        }
    }

    fn words(seq: u64, run: u64, text: &str) -> Item {
        item(
            seq,
            run,
            Entry::Words(Message {
                id: MessageId(seq),
                delivery: Delivery::Boundary,
                text: text.into(),
                files: vec![],
                speaker: None,
            }),
        )
    }

    fn proposal(seq: u64, run: u64) -> [Item; 3] {
        let answer = Answer {
            blocks: vec![
                Block::Call {
                    id: "first".into(),
                    item_id: None,
                    tool: "read".into(),
                    args: Json("{}".into()),
                },
                Block::Text("Checking".into()),
                Block::Call {
                    id: "second".into(),
                    item_id: None,
                    tool: "correct".into(),
                    args: Json(ARGS.into()),
                },
            ],
            end: Some(Stop::Calls),
            native_stop: None,
        };
        [
            item(
                seq,
                run,
                Entry::Answer {
                    request: 1,
                    attempt: 1,
                    answer,
                },
            ),
            item(
                seq + 1,
                run,
                Entry::Loop(Event::Called {
                    attempt: 1,
                    kinds: vec![Kind::Read, Kind::Outward],
                }),
            ),
            item(seq + 2, run, Entry::Loop(Event::Allowed { id: 1, rev: 2 })),
        ]
    }

    #[test]
    fn recovery_uses_only_words_placed_before_the_proposing_answer() {
        let mut items = vec![
            words(1, 1, "old Thursday"),
            item(2, 1, Entry::Placed(MessageId(1))),
            words(3, 1, "now Thursday"),
            item(4, 1, Entry::Placed(MessageId(3))),
            words(5, 1, "Thursday pending"),
        ];
        items.extend(proposal(6, 1));
        let select = |items: &[Item], act: &Act| {
            resolve(
                items,
                &[],
                &[],
                &BTreeSet::new(),
                &key("here"),
                RunId(1),
                act,
            )
        };
        let (call, line) = select(&items, &ACT).unwrap();
        assert_eq!(call.act, ACT);
        assert_eq!(call.tool, "correct");
        assert_eq!(call.args, ARGS);
        assert_eq!(line.at, At(103));
        assert_eq!(line.source.revision, 3);
        assert!(
            resolve(
                &items,
                &[],
                &[],
                &BTreeSet::from([3]),
                &key("here"),
                RunId(1),
                &ACT
            )
            .is_err()
        );
        items.push(item(9, 1, Entry::Placed(MessageId(5))));
        items.push(words(10, 1, "later Thursday"));
        items.push(item(11, 1, Entry::Placed(MessageId(10))));
        assert_eq!(select(&items, &ACT).unwrap(), (call, line));
        assert!(select(&items, &Act { rev: 1, ..ACT }).is_err());
    }

    #[test]
    fn repeated_act_numbers_use_the_requested_run_and_inclusive_fork_origin() {
        let mut items = vec![
            words(1, 1, "first Thursday"),
            item(2, 1, Entry::Placed(MessageId(1))),
        ];
        items.extend(proposal(3, 1));
        items.push(words(6, 2, "second Thursday"));
        items.push(item(7, 2, Entry::Placed(MessageId(6))));
        items.extend(proposal(8, 2));
        let origins = [(1, key("root")), (6, key("parent\"name"))];
        let select = |run, withdrawn: &[u64]| {
            resolve(
                &items,
                &[],
                &origins,
                &withdrawn.iter().copied().collect(),
                &key("fork"),
                RunId(run),
                &ACT,
            )
            .map(|(_, line)| line)
        };
        let first = select(1, &[]).unwrap();
        assert!(first.source.id.contains(r#""name":"root""#));
        assert!(first.source.id.ends_with("/1/0"));
        let second = select(2, &[]).unwrap();
        assert!(second.source.id.contains(r#""name":"parent\"name""#));
        assert!(second.source.id.ends_with("/6/0"));
        assert!(
            select(2, &[6]).is_err(),
            "cannot borrow a previous run's line"
        );
        assert!(select(2, &[1, 6]).is_err());
        assert!(select(3, &[]).is_err());
    }
}
