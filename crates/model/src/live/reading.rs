// SPDX-License-Identifier: AGPL-3.0-only
//! Which files each route takes beside text. A pair of route and type is here
//! only if the provider documents it or a test of the client covers it. Every
//! other pair counts as unsupported, because a refused request would stay in
//! the conversation and fail again with every later message.
use super::{
    Gateway,
    subscription::Provider,
    transport::{Carrier, Http},
};
use crate::relay::Reader;
use psys_outlets::{capability::Capability, media::Reads};
use psys_types::Format;

const PICTURES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];
const PAPERS: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "application/pdf",
];
/// GPT-6.3 Astra is the one model that listens on the Responses API.
const LISTENING: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "application/pdf",
    "audio/wav",
    "audio/mpeg",
    "audio/mp4",
    "audio/ogg",
];
/// Google documents pictures and WAV for its Chat Completions endpoint, and
/// PDF only for its own API.
const GOOGLE: &[&str] = &["image/png", "image/jpeg", "image/webp", "audio/wav"];
const XAI: &[&str] = &["image/png", "image/jpeg", "image/webp"];
const RECORDINGS: &[&str] = &["audio/wav"];

/// Claude takes 10 MB of Base64 for one picture.
const CLAUDE_PICTURE: u64 = 7 << 20;
/// Google takes 20 MB for a request with its files in it, as Base64.
const GOOGLE_REQUEST: u64 = 14 << 20;
/// A worker sends a Messages request to its hub twice, with and without the
/// cache marks, in one body of 64 MiB.
const TWICE: u64 = 22 << 20;
/// An official client documents no limit. Stay well inside one line of it.
const CLIENT: u64 = 20 << 20;

/// What the provider's own API takes, by the maker of the model.
fn direct(format: Format, model: &str) -> Reads {
    let model = model.rsplit('/').next().unwrap_or(model);
    match format {
        Format::Messages if model.starts_with("claude-") => Reads {
            image: CLAUDE_PICTURE,
            ..Reads::of(PAPERS)
        },
        Format::Responses if model.starts_with("gpt-6.3-astra") => Reads::of(LISTENING),
        Format::Responses if model.starts_with("gpt-audio") => Reads::NOTHING,
        Format::Responses if model.starts_with("gpt-") => Reads::of(PAPERS),
        Format::Responses if model.starts_with("grok-") => Reads::of(XAI),
        _ => Reads::NOTHING,
    }
}

/// Chat Completions, where each provider reads its own selection.
fn chat(google: bool, openai: bool, model: &str) -> Reads {
    let model = model.rsplit('/').next().unwrap_or(model);
    if google && model.starts_with("gemini-") {
        Reads {
            bytes: GOOGLE_REQUEST,
            ..Reads::of(GOOGLE)
        }
    } else if openai && model.starts_with("gpt-audio") {
        Reads::of(RECORDINGS)
    } else if openai && model.starts_with("gpt-") {
        Reads::of(PAPERS)
    } else {
        Reads::NOTHING
    }
}

fn client() -> Reads {
    Reads {
        bytes: CLIENT,
        image: CLAUDE_PICTURE,
        ..Reads::of(PICTURES)
    }
}

impl Gateway {
    pub(super) fn reading(&self, model: &str) -> Reads {
        let reads = match &self.carrier {
            Carrier::Http(Http {
                riya: Some(route), ..
            }) => chat(route.google, route.openai, model),
            Carrier::Http(_) => direct(self.format, model),
            Carrier::Grok(..) => Reads::NOTHING,
            Carrier::Subscription(lane) => match lane.provider {
                Provider::Claude | Provider::Grok | Provider::Antigravity => client(),
                _ => Reads::NOTHING,
            },
            Carrier::Direct(_) => Reads::of(PICTURES),
            Carrier::Hub(hub) => match hub.reader() {
                Reader::Direct => direct(self.format, model),
                // Only the clients that take Messages are known to see.
                Reader::Client if self.format == Format::Messages => client(),
                Reader::ChatGpt => Reads::of(PICTURES),
                // The hub names no provider, so nothing is confirmed.
                Reader::Client | Reader::Chat(_) => Reads::NOTHING,
            },
        };
        let reads = if matches!(self.carrier, Carrier::Hub(_)) && self.format == Format::Messages {
            Reads {
                bytes: reads.bytes.min(TWICE),
                ..reads
            }
        } else {
            reads
        };
        // Records decide where there are any. They prove pictures and nothing
        // else, and a request with another file would be refused.
        match &self.verified {
            None => reads,
            Some(_) if !self.proves(model, &Capability::Vision) => Reads::NOTHING,
            Some(_) => Reads {
                types: if reads.types.contains(&"image/gif") {
                    PICTURES
                } else if reads.types.contains(&"image/png") {
                    XAI
                } else {
                    &[]
                },
                ..reads
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::media::LIMIT;

    const PDF: &str = "application/pdf";

    fn reads(reads: Reads, mime: &str) -> bool {
        reads.types.contains(&mime)
    }

    #[test]
    fn each_provider_gets_only_what_it_documents() {
        let claude = direct(Format::Messages, "claude-opus-5-6");
        assert!(reads(claude, PDF) && reads(claude, "image/png"));
        let gpt = direct(Format::Responses, "gpt-6.2-sol");
        assert!(reads(gpt, PDF) && !reads(gpt, "audio/wav"));
        assert!(reads(
            direct(Format::Responses, "gpt-6.3-astra"),
            "audio/mpeg"
        ));
        assert!(!reads(direct(Format::Responses, "grok-4.7"), PDF));
        let gemini = chat(true, false, "gemini-4-neon");
        assert!(reads(gemini, "audio/wav") && !reads(gemini, PDF));
        assert!(gemini.bytes < LIMIT);
        assert!(reads(chat(false, true, "gpt-6.2-sol"), PDF));
        for all in [claude, gpt, gemini] {
            assert!(!reads(all, "video/mp4"));
        }
    }

    #[test]
    fn an_unconfirmed_route_takes_no_file() {
        let chats = ["deepseek-flash-latest", "gpt-6.2-sol", "gemini-4-neon"];
        for model in chats {
            assert_eq!(chat(false, false, model), Reads::NOTHING);
        }
        assert_eq!(direct(Format::Messages, "glm-5.4"), Reads::NOTHING);
        assert_eq!(direct(Format::Responses, "unknown"), Reads::NOTHING);
    }
}
