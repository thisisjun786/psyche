// SPDX-License-Identifier: AGPL-3.0-only
//! ElevenLabs speech.
use super::{Line, VoiceSettings, found, sayable};
use psys_outlets::{
    BoxFuture, Cancel, PortError,
    voice::{AudioClip, AudioFormat, SpeechRequest, TextToSpeech, VoiceError},
};
use reqwest::Method;
use serde_json::json;
use std::time::Duration;

const URL: &str = "https://api.elevenlabs.io";
const PLACE: &str = "PSYCHE_ELEVENLABS_URL";
const KEYS: [&str; 2] = ["PSYCHE_KEY_ELEVENLABS", "ELEVENLABS_API_KEY"];

/// The most characters that a model takes at once.
fn longest(model: &str) -> usize {
    match model {
        "eleven_v3" => 5_000,
        "eleven_multilingual_v2" => 10_000,
        "eleven_flash_v2" => 30_000,
        "eleven_flash_v2_5" => 40_000,
        // The provider refuses what another model does not take.
        _ => 100_000,
    }
}

/// Speech in a voice of the account. The host names the voice in each request.
#[derive(Clone)]
pub struct ElevenSpeak(Line);

impl ElevenSpeak {
    pub const MODEL: &'static str = "eleven_multilingual_v2";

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

impl TextToSpeech for ElevenSpeak {
    fn name(&self) -> &str {
        &self.0.model
    }

    fn speak<'a>(
        &'a self,
        request: &'a SpeechRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<AudioClip, VoiceError>> {
        Box::pin(async move {
            sayable(request, longest(&self.0.model))?;
            if request.instructions.is_some() {
                return Err(VoiceError::Unsupported(
                    "This provider takes no instructions on how to speak",
                ));
            }
            let voice = request.voice.as_deref().unwrap_or_default();
            if voice.is_empty() || !voice.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return Err(VoiceError::Unsupported("Name a voice of this provider"));
            }
            let mut body = json!({"text":request.text,"model_id":self.0.model});
            if let Some(speed) = request.speed {
                body["voice_settings"] = json!({ "speed": speed });
            }
            let format = match request.format {
                // 44.1 kHz needs a larger plan.
                AudioFormat::Wav => "wav_24000",
                AudioFormat::Mp3 => "mp3_44100_128",
                AudioFormat::Opus => "opus_48000_64",
            };
            let call = self.0.request(Method::POST, &["text-to-speech", voice]);
            let call = self.0.signed(call, "xi-api-key", "");
            let call = call.query(&[("output_format", format)]);
            self.0.clip(call, &body, request.format, cancel).await
        })
    }
}
