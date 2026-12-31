// SPDX-License-Identifier: AGPL-3.0-only
//! Stable tags for reducer inputs within a versioned journal item.
use crate::codec::{BAD, get};
use psys_outlets::store::StoreError;
use psys_types::events::{Event, Found, ModelError};
use psys_types::{Delivery, Kind, MessageId};
use serde_json::{Value, json};

fn kinds(values: &[Kind]) -> Vec<&'static str> {
    values
        .iter()
        .map(|kind| match kind {
            Kind::Read => "read",
            Kind::Outward => "outward",
            Kind::Child => "child",
        })
        .collect()
}

fn parse_kinds(v: &Value) -> Result<Vec<Kind>, StoreError> {
    get::<Vec<&str>>(v, "kinds")?
        .into_iter()
        .map(|kind| match kind {
            "read" => Ok(Kind::Read),
            "outward" => Ok(Kind::Outward),
            "child" => Ok(Kind::Child),
            _ => Err(BAD),
        })
        .collect()
}

pub(super) fn encode(event: &Event) -> Value {
    match event {
        Event::Go => json!({"event":"go"}),
        Event::Ready { attempt } => json!({"event":"ready","attempt":attempt}),
        Event::Called { attempt, kinds: k } => {
            json!({"event":"called","attempt":attempt,"kinds":kinds(k)})
        }
        Event::CutOff { attempt, kinds: k } => {
            json!({"event":"cut_off","attempt":attempt,"kinds":kinds(k)})
        }
        Event::Answered { attempt } => json!({"event":"answered","attempt":attempt}),
        Event::Failed { attempt, error } => {
            let error = match error {
                ModelError::TooLong => "too_long",
                ModelError::Later => "later",
                ModelError::MalformedStream => "malformed_stream",
                ModelError::LocalPolicyBlock => "local_policy_block",
                ModelError::Fatal => "fatal",
            };
            json!({"event":"failed","attempt":attempt,"error":error})
        }
        Event::Compacted { attempt, success } => {
            json!({"event":"compacted","attempt":attempt,"success":success})
        }
        Event::Wake { attempt } => json!({"event":"wake","attempt":attempt}),
        Event::Allowed { id, rev } => json!({"event":"allowed","id":id,"rev":rev}),
        Event::Background { id, rev } => json!({"event":"background","id":id,"rev":rev}),
        Event::PolicyDenied { id, rev } => json!({"event":"policy_denied","id":id,"rev":rev}),
        Event::PolicyBlocked { id, rev } => json!({"event":"policy_blocked","id":id,"rev":rev}),
        Event::Denied { id, rev } => json!({"event":"denied","id":id,"rev":rev}),
        Event::Ask { id, rev } => json!({"event":"ask","id":id,"rev":rev}),
        Event::Unsure { id, rev } => json!({"event":"unsure","id":id,"rev":rev}),
        Event::Result { id } => json!({"event":"result","id":id}),
        Event::ChildDone { id } => json!({"event":"child_done","id":id}),
        Event::Yes { id, rev } => json!({"event":"yes","id":id,"rev":rev}),
        Event::No { id, rev } => json!({"event":"no","id":id,"rev":rev}),
        Event::Said { id, delivery } => {
            let delivery = match delivery {
                Delivery::Immediate => "immediate",
                Delivery::Boundary => "boundary",
                Delivery::FollowUp => "follow_up",
            };
            json!({"event":"said","id":id.0,"delivery":delivery})
        }
        Event::Stop => json!({"event":"stop"}),
        Event::Gone { cut, sure } => json!({"event":"gone","cut":cut,"sure":sure}),
        Event::PowerOn => json!({"event":"power_on"}),
        Event::Checked { id, found } => {
            let found = match found {
                Found::Happened => "happened",
                Found::Not => "not",
                Found::CannotTell => "cannot_tell",
            };
            json!({"event":"checked","id":id,"found":found})
        }
    }
}

pub(super) fn decode(v: &Value) -> Result<Event, StoreError> {
    let attempt = || get(v, "attempt");
    let id = || get(v, "id");
    let rev = || get(v, "rev");
    Ok(match get(v, "event")? {
        "go" => Event::Go,
        "ready" => Event::Ready {
            attempt: attempt()?,
        },
        "called" => Event::Called {
            attempt: attempt()?,
            kinds: parse_kinds(v)?,
        },
        "cut_off" => Event::CutOff {
            attempt: attempt()?,
            kinds: parse_kinds(v)?,
        },
        "answered" => Event::Answered {
            attempt: attempt()?,
        },
        "failed" => Event::Failed {
            attempt: attempt()?,
            error: match get(v, "error")? {
                "too_long" => ModelError::TooLong,
                "later" => ModelError::Later,
                "malformed_stream" => ModelError::MalformedStream,
                "local_policy_block" => ModelError::LocalPolicyBlock,
                "fatal" => ModelError::Fatal,
                _ => return Err(BAD),
            },
        },
        "compacted" => Event::Compacted {
            attempt: attempt()?,
            success: get(v, "success")?,
        },
        "wake" => Event::Wake {
            attempt: attempt()?,
        },
        "allowed" => Event::Allowed {
            id: id()?,
            rev: rev()?,
        },
        "background" => Event::Background {
            id: id()?,
            rev: rev()?,
        },
        "policy_denied" => Event::PolicyDenied {
            id: id()?,
            rev: rev()?,
        },
        "policy_blocked" => Event::PolicyBlocked {
            id: id()?,
            rev: rev()?,
        },
        "denied" => Event::Denied {
            id: id()?,
            rev: rev()?,
        },
        "ask" => Event::Ask {
            id: id()?,
            rev: rev()?,
        },
        "unsure" => Event::Unsure {
            id: id()?,
            rev: rev()?,
        },
        "result" => Event::Result { id: id()? },
        "child_done" => Event::ChildDone { id: id()? },
        "yes" => Event::Yes {
            id: id()?,
            rev: rev()?,
        },
        "no" => Event::No {
            id: id()?,
            rev: rev()?,
        },
        "said" => Event::Said {
            id: MessageId(id()?),
            delivery: match get(v, "delivery")? {
                "immediate" => Delivery::Immediate,
                "boundary" => Delivery::Boundary,
                "follow_up" => Delivery::FollowUp,
                _ => return Err(BAD),
            },
        },
        "stop" => Event::Stop,
        "gone" => Event::Gone {
            cut: get(v, "cut")?,
            sure: get(v, "sure")?,
        },
        "power_on" => Event::PowerOn,
        "checked" => Event::Checked {
            id: id()?,
            found: match get(v, "found")? {
                "happened" => Found::Happened,
                "not" => Found::Not,
                "cannot_tell" => Found::CannotTell,
                _ => return Err(BAD),
            },
        },
        _ => return Err(BAD),
    })
}
