// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche mail`: mail that this installation sends from the account in `connections.json`. Each
//! one goes through the delivery ledger, so one with an unknown end is never sent twice by itself.
//! That also holds for one whose program ended midway: the next try under its name looks for it.
use crate::{
    cli::Exit, connections::Connections, live::Wall, pieria::Product, pieria::reports,
    program::Failure,
};
use psys_backend::{
    channel::{Channels, Outbound, Place},
    delivery::{Deliveries, State},
};
use psys_model::Clock as _;
use serde_json::json;
use std::{
    io::{self, Read, Write},
    path::PathBuf,
    sync::Arc,
};

const USAGE: &str = "expected mail check, or mail send TO SUBJECT with the text on standard input, \
    each with an optional --id NAME and --sessions DIR. mail send --id NAME --again sends one with an \
    unknown end once more";
/// The name in the ledger.
const CHANNEL: &str = "mail";
/// A longer text is a file, and this command sends none.
const LIMIT: u64 = 4 * 1024 * 1024;

enum Request {
    Check,
    Send { to: String, subject: String },
}

struct Asked {
    request: Request,
    id: Option<String>,
    /// The person accepts that one with an unknown end may arrive twice.
    again: bool,
    sessions: Option<PathBuf>,
}

fn parse(args: &[String]) -> Option<Asked> {
    let (mut words, mut id, mut sessions, mut again) = (vec![], None, None, false);
    let mut args = args.iter().skip(1);
    while let Some(arg) = args.next() {
        let slot = match arg.as_str() {
            "--id" => &mut id,
            "--sessions" => &mut sessions,
            "--again" if !again => {
                again = true;
                continue;
            }
            flag if flag.starts_with("--") => return None,
            word => {
                words.push(word.to_owned());
                continue;
            }
        };
        let value = args.next().filter(|value| !value.trim().is_empty())?;
        if slot.replace(value.clone()).is_some() {
            return None;
        }
    }
    let request = match words.as_slice() {
        [check] if check == "check" => Request::Check,
        [send, to, subject] if send == "send" => Request::Send {
            to: to.clone(),
            subject: subject.clone(),
        },
        _ => return None,
    };
    if again && (id.is_none() || matches!(request, Request::Check)) {
        return None;
    }
    Some(Asked {
        request,
        id,
        again,
        sessions: sessions.map(PathBuf::from),
    })
}

/// # Errors
/// There is no mail account, or the ledger cannot be used.
pub fn execute(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let asked = parse(args).ok_or_else(|| Failure::new(Exit::Usage, USAGE))?;
    let settings = Connections::load()?.mail;
    let settings = settings.ok_or_else(|| {
        Failure::new(
            Exit::Config,
            "connections.json names no mail account to send from",
        )
    })?;
    let mail = settings.open(CHANNEL)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let Request::Send { to, subject } = asked.request else {
        let checked = rt.block_on(mail.check());
        checked.map_err(|cause| Failure::new(Exit::Failed, cause))?;
        writeln!(out, "ready")?;
        return Ok(Exit::Success);
    };
    let mut text = String::new();
    io::stdin().take(LIMIT + 1).read_to_string(&mut text)?;
    if text.len() as u64 > LIMIT {
        return Err(Failure::new(
            Exit::Usage,
            "the text is longer than 4 MiB; nothing was sent",
        ));
    }
    let owner = Product::load()?.owner;
    let dir = match asked.sessions {
        Some(dir) => dir,
        None => {
            let home = crate::config::home().map_err(|e| Failure::new(Exit::Config, e))?;
            home.join("sessions")
        }
    };
    let now = Wall.now();
    let id = asked.id.unwrap_or_else(|| {
        let id = format!("{}-{}", now.0, std::process::id());
        // If this program ends midway, only this name leads back to the mail.
        eprintln!("psyche: sending this mail as --id {id}");
        id
    });
    let name = id.clone();
    let id = format!("mail-{id}");
    let place = Place {
        channel: CHANNEL.into(),
        room: to,
        topic: None,
    };
    let message = Outbound::text(place, text).with_subject(subject);
    let failed = |error: psys_backend::Error| Failure::new(Exit::Session, error.to_string());
    let sent = reports::Mail::at(&dir, &owner);
    let Some(_alone) = sent.alone(&id)? else {
        let detail = "another program is sending it right now";
        writeln!(out, "{}", json!({"id":name,"state":"open","detail":detail}))?;
        return Ok(Exit::Failed);
    };
    let delivery = rt.block_on(async {
        let ledger = sent.store;
        let deliveries = Deliveries::new(&ledger);
        deliveries.enqueue(&id, &message, now).await?;
        // Nobody else is sending it, so one that is still under way was cut off.
        deliveries.cut_off(&id, now).await?;
        let mut channels = Channels::default();
        channels.add_sender(Arc::new(mail))?;
        if asked.again {
            let found = channels.look(&ledger, &id, now).await?;
            if matches!(found.state, State::Uncertain { .. }) {
                deliveries.accept_duplicate(&id, now).await?;
            }
        }
        match channels.deliver(&ledger, &id, &|| Wall.now()).await {
            // It went out under this name before.
            Err(psys_backend::Error::Finished) => {
                Deliveries::new(&ledger).caught_up(&id, now).await
            }
            sent => sent,
        }
    });
    let state = delivery.map_err(failed)?.state;
    let (word, detail, exit) = match state {
        State::Delivered(receipt) => ("delivered", receipt.message, Exit::Success),
        State::Uncertain { .. } => (
            "unknown",
            "it may have gone out, and nothing was sent again; the same --id looks for it once more, \
             and with --again it is sent even if it may then arrive twice"
                .into(),
            Exit::Failed,
        ),
        State::Failed {
            reason, retry_ms, ..
        } => match retry_ms {
            Some(_) => ("later", reason, Exit::Failed),
            None => ("refused", reason, Exit::Failed),
        },
        other => ("open", format!("{other:?}"), Exit::Failed),
    };
    writeln!(out, "{}", json!({"id":name,"state":word,"detail":detail}))?;
    Ok(exit)
}
