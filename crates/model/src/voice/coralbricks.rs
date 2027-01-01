// SPDX-License-Identifier: AGPL-3.0-only
//! CoralBricks, paid by use.
use super::{Line, MAX_JSON, VoiceSettings, file, form, found, sayable, until};
use psys_outlets::{
    BoxFuture, Cancel, PortError,
    voice::{
        AudioClip, AudioFormat, SpeechRequest, SpeechToText, TextToSpeech, Transcript,
        TranscriptionRequest, VoiceError,
    },
};
use reqwest::Method;
use serde_json::{Value, json};
use std::time::Duration;

const URL: &str = "https://inference.coralbricks.ai/v1";
const PLACE: &str = "PSYCHE_CORALBRICKS_VOICE_URL";
/// Only the key that is paid by use. The key of a subscription stays out.
const KEYS: [&str; 1] = ["PSYCHE_KEY_CORALBRICKS_PAYG"];
/// The limit of the OpenAI endpoint that this one follows. CoralBricks
/// publishes none of its own.
const LONGEST: usize = 4096;

/// Speech from the Qwen3-TTS models.
#[derive(Clone)]
pub struct CoralSpeak(Line);

impl CoralSpeak {
    pub const MODEL: &'static str = "qwen3-tts-value";
    /// A Korean voice.
    pub const VOICE: &'static str = "Sohee";

    /// # Errors
    /// Fails if a setting is invalid or the key cannot be read.
    pub fn new(settings: &VoiceSettings) -> Result<Self, PortError> {
        Line::open(settings).map(Self)
    }

    /// `None` without a key. `lookup` finds a key by its name.
    ///
    /// # Errors
    /// Fails if there is a key that cannot be used.
    pub fn open(lookup: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, PortError> {
        let settings = found(&KEYS, PLACE, lookup, URL, Self::MODEL);
        settings.as_ref().map(Self::new).transpose()
    }

    /// The longest one request may take.
    #[must_use]
    pub const fn waiting(mut self, wait: Duration) -> Self {
        self.0.wait = wait;
        self
    }
}

impl TextToSpeech for CoralSpeak {
    fn name(&self) -> &str {
        &self.0.model
    }

    fn speak<'a>(
        &'a self,
        request: &'a SpeechRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<AudioClip, VoiceError>> {
        Box::pin(async move {
            sayable(request, LONGEST)?;
            let mut body = json!({
                "model":self.0.model,
                "input":request.text,
                "voice":request.voice.as_deref().unwrap_or(Self::VOICE),
                "response_format":match request.format {
                    AudioFormat::Wav => "wav",
                    AudioFormat::Mp3 => "mp3",
                    AudioFormat::Opus => "opus",
                },
            });
            // The model speaks at 24 kHz. Messengers expect Opus at 48 kHz.
            if request.format == AudioFormat::Opus {
                body["sample_rate"] = json!(48_000);
            }
            if let Some(speed) = request.speed {
                body["speed"] = json!(speed);
            }
            if let Some(instructions) = &request.instructions {
                body["instructions"] = json!(instructions);
            }
            let call = self.0.bearer(Method::POST, &["audio", "speech"]);
            self.0.clip(call, &body, request.format, cancel).await
        })
    }
}

/// Transcripts without speakers.
#[derive(Clone)]
pub struct CoralListen(Line);

impl CoralListen {
    /// The cheapest.
    pub const MODEL: &'static str = "qwen3-asr-1.7b-value";
    /// More accurate.
    pub const ACCURATE: &'static str = "cohere-transcribe-2.0-value";

    /// # Errors
    /// Fails if a setting is invalid or the key cannot be read.
    pub fn new(settings: &VoiceSettings) -> Result<Self, PortError> {
        Line::open(settings).map(Self)
    }

    /// `None` without a key. `lookup` finds a key by its name. `model` is
    /// [`Self::MODEL`] or [`Self::ACCURATE`].
    ///
    /// # Errors
    /// Fails if there is a key that cannot be used.
    pub fn open(
        model: &str,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, PortError> {
        let settings = found(&KEYS, PLACE, lookup, URL, model);
        settings.as_ref().map(Self::new).transpose()
    }

    /// The longest one request may take.
    #[must_use]
    pub const fn waiting(mut self, wait: Duration) -> Self {
        self.0.wait = wait;
        self
    }

    /// The one language to name. Without it the model finds out by itself.
    fn language(languages: &[String]) -> Result<Option<&str>, VoiceError> {
        if !languages.iter().all(|code| form::language(code)) {
            return Err(VoiceError::Unsupported("A language code is invalid"));
        }
        // Naming one of several would bend the others into it.
        Ok(match languages {
            [only] => Some(only),
            _ => None,
        })
    }
}

impl SpeechToText for CoralListen {
    fn name(&self) -> &str {
        &self.0.model
    }

    fn diarizes(&self) -> bool {
        false
    }

    fn transcribe<'a>(
        &'a self,
        request: &'a TranscriptionRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Transcript, VoiceError>> {
        Box::pin(async move {
            if request.diarize {
                return Err(VoiceError::Unsupported(
                    "This model cannot tell speakers apart",
                ));
            }
            let file = file(request)?;
            let mut fields = vec![("model", &*self.0.model), ("response_format", "json")];
            if let Some(language) = Self::language(&request.languages)? {
                fields.push(("language", language));
            }
            let call = self.0.bearer(Method::POST, &["audio", "transcriptions"]);
            let call = form::upload(call, &fields, file, &request.audio)?;
            let reply = until(cancel, self.0.send(call, MAX_JSON)).await?;
            read(&reply.json()).ok_or(VoiceError::Broken)
        })
    }
}

fn read(body: &Value) -> Option<Transcript> {
    Some(Transcript {
        text: body["text"].as_str()?.trim().to_owned(),
        // OpenAI's form, which the provider says it follows.
        duration_secs: [&body["duration"], &body["usage"]["seconds"]]
            .into_iter()
            .find_map(Value::as_f64),
        ..Transcript::default()
    })
}
