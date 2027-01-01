// SPDX-License-Identifier: AGPL-3.0-only
//! Speech to text and text to speech over HTTP, behind the ports of
//! [`psys_outlets::voice`]. One call makes one attempt: nothing here retries a
//! paid request, follows a redirect or turns to another provider.
//!
//! Each adapter opens only if its key is set. Without one there is no voice and
//! everything else goes on. Nothing here reads the environment by itself.
mod coralbricks;
mod elevenlabs;
mod form;
mod soniox;
#[cfg(test)]
mod tests;

pub use coralbricks::{CoralListen, CoralSpeak};
pub use elevenlabs::ElevenSpeak;
pub use soniox::SonioxListen;

use crate::{
    lanes::{Reply, address, fetch, key_header, secret},
    live::http_client,
};
use psys_outlets::{
    Cancel, PortError,
    capability::public_name,
    voice::{AudioClip, AudioFormat, SpeechRequest, TranscriptionRequest, VoiceError},
};
use reqwest::{Client, Method, RequestBuilder, Url, header::CONTENT_TYPE};
use serde_json::Value;
use std::time::Duration;

/// A recording in a compressed format lasts about half an hour at this size.
const MAX_AUDIO: usize = 25 << 20;
/// A transcript with the time of each word.
const MAX_JSON: usize = 32 << 20;
const WAIT: Duration = Duration::from_secs(120);

/// One provider account. It has no `Debug`, because it can hold a key.
#[derive(Clone)]
pub struct VoiceSettings {
    /// The API root, with or without its version.
    pub url: String,
    /// The key, an absolute `RIYA_FILE:` or a `RIYA_KEYCHAIN:` reference.
    pub key: String,
    pub model: String,
}

/// The first of `names` that has a value, for a host that keeps its keys in the
/// environment or anywhere else. `place` is the name of another address, such as
/// one in another region.
fn found(
    names: &[&str],
    place: &str,
    lookup: impl Fn(&str) -> Option<String>,
    url: &str,
    model: &str,
) -> Option<VoiceSettings> {
    let key = names.iter().find_map(|name| {
        let key = lookup(name)?;
        let key = key.trim();
        (!key.is_empty()).then(|| key.to_owned())
    })?;
    Some(VoiceSettings {
        url: lookup(place).unwrap_or_else(|| url.into()),
        key,
        model: model.into(),
    })
}

/// A connection to one provider. Clones share the HTTP pool.
#[derive(Clone)]
struct Line {
    client: Client,
    root: Url,
    key: String,
    model: String,
    /// The longest one request may take.
    wait: Duration,
}

impl Line {
    fn open(settings: &VoiceSettings) -> Result<Self, PortError> {
        let invalid = || PortError("Invalid voice provider configuration".into());
        let root = address(&settings.url).ok_or_else(invalid)?;
        if !public_name(&settings.model) {
            return Err(invalid());
        }
        Ok(Self {
            client: http_client(&root)
                .and_then(|client| client.build().ok())
                .ok_or_else(invalid)?,
            root,
            key: secret(&settings.key)?,
            model: settings.model.clone(),
            wait: WAIT,
        })
    }

    /// A request below `v1`. Each part becomes one segment of the address.
    fn request(&self, method: Method, parts: &[&str]) -> RequestBuilder {
        let mut url = self.root.clone();
        let root = url.path().trim_end_matches('/');
        let root = root.strip_suffix("/v1").unwrap_or(root).to_owned();
        url.set_path(&root);
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().push("v1").extend(parts);
        }
        self.client.request(method, url)
    }

    fn signed(&self, request: RequestBuilder, name: &str, prefix: &str) -> RequestBuilder {
        match key_header(prefix, &self.key) {
            Some(value) => request.header(name, value),
            None => request,
        }
    }

    fn bearer(&self, method: Method, parts: &[&str]) -> RequestBuilder {
        self.signed(self.request(method, parts), "authorization", "Bearer ")
    }

    /// Send once. An answer with a failed status is an error.
    async fn send(&self, request: RequestBuilder, limit: usize) -> Result<Reply, VoiceError> {
        let reply = tokio::time::timeout(self.wait, fetch(request, limit))
            .await
            .map_err(|_| VoiceError::TimedOut)?
            .map_err(|_| VoiceError::Unavailable)?;
        match failure(&reply) {
            Some(error) => Err(error),
            None => Ok(reply),
        }
    }

    async fn clip(
        &self,
        request: RequestBuilder,
        body: &Value,
        format: AudioFormat,
        cancel: &Cancel,
    ) -> Result<AudioClip, VoiceError> {
        let request = request
            .header(CONTENT_TYPE, "application/json")
            .body(body.to_string());
        let reply = until(cancel, self.send(request, MAX_AUDIO)).await?;
        AudioClip::new(reply.bytes, format)
    }
}

/// Stop waiting once the caller does. A cancelled caller sends nothing.
async fn until<T>(
    cancel: &Cancel,
    work: impl Future<Output = Result<T, VoiceError>>,
) -> Result<T, VoiceError> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(VoiceError::Cancelled),
        done = work => done,
    }
}

/// What a failed status means. `None` if it is a success.
fn failure(reply: &Reply) -> Option<VoiceError> {
    Some(match reply.status {
        200..=299 => return None,
        401..=403 => VoiceError::Access,
        // An account without credit does not recover by waiting.
        429 if spent(&reply.json()) => VoiceError::Access,
        429 => VoiceError::Limited { after: reply.wait },
        408 | 500.. => VoiceError::Unavailable,
        _ => VoiceError::Rejected,
    })
}

fn spent(body: &Value) -> bool {
    let error = &body["error"];
    [&error["code"], &error["type"]]
        .into_iter()
        .any(|code| code == "insufficient_quota")
}

/// The name and type to send a recording under.
fn file(request: &TranscriptionRequest) -> Result<(&'static str, &'static str), VoiceError> {
    if request.audio.is_empty() {
        return Err(VoiceError::Unsupported("The recording is empty"));
    }
    if request.audio.len() > MAX_AUDIO {
        return Err(VoiceError::Unsupported("The recording is over 25 MiB"));
    }
    let mime = request.mime.split(';').next().unwrap_or_default().trim();
    Ok(match &*mime.to_ascii_lowercase() {
        "audio/ogg" | "audio/opus" | "application/ogg" => ("audio.ogg", "audio/ogg"),
        "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => ("audio.wav", "audio/wav"),
        "audio/mpeg" | "audio/mp3" => ("audio.mp3", "audio/mpeg"),
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => ("audio.m4a", "audio/mp4"),
        "audio/aac" => ("audio.aac", "audio/aac"),
        "audio/flac" | "audio/x-flac" => ("audio.flac", "audio/flac"),
        "audio/webm" | "video/webm" => ("audio.webm", "audio/webm"),
        _ => {
            return Err(VoiceError::Unsupported(
                "This type of recording is not supported",
            ));
        }
    })
}

/// Refuse what no provider can say.
fn sayable(request: &SpeechRequest, longest: usize) -> Result<(), VoiceError> {
    if request.text.trim().is_empty() {
        return Err(VoiceError::Unsupported("There is nothing to say"));
    }
    if request.text.chars().count() > longest {
        return Err(VoiceError::Unsupported("The text is too long to say"));
    }
    if request.speed.is_some_and(|s| !s.is_finite() || s <= 0.0) {
        return Err(VoiceError::Unsupported("The speed has to be above zero"));
    }
    Ok(())
}
