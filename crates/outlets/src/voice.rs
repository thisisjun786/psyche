// SPDX-License-Identifier: AGPL-3.0-only
//! Speech to text and text to speech. The host chooses the provider, the voice,
//! the manner of speaking and the moment to speak ([0006]).
//!
//! A transcript is what somebody seems to have said. It is ordinary input and
//! never an approval: an outward act still needs its own card ([0002]).
//!
//! [0002]: ../../../docs/decisions/0002-approve-the-exact-act.md
//! [0006]: ../../../docs/decisions/0006-lina-is-built-on-psyche.md
use crate::{BoxFuture, Cancel};
use std::{fmt, sync::Arc, time::Duration};

/// A recording to write down.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptionRequest {
    pub audio: Arc<[u8]>,
    /// The type of the recording, such as `audio/ogg`.
    pub mime: String,
    /// ISO 639-1 codes of the languages to expect, the likeliest first. Empty
    /// leaves the choice to the provider.
    pub languages: Vec<String>,
    /// Ask who says what. A provider that cannot tell refuses the request
    /// before it sends anything.
    pub diarize: bool,
}

/// Words that one person says without a break.
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub text: String,
    /// One of [`Transcript::speakers`]. `None` if nobody told the voices apart.
    pub speaker: Option<String>,
    pub start_secs: f64,
    pub end_secs: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Transcript {
    /// Empty if nobody speaks.
    pub text: String,
    /// In the order they were said. Empty if the provider reports no times.
    pub segments: Vec<Segment>,
    /// `speaker_1`, `speaker_2` and so on, in the order they first speak. A
    /// name holds only within this transcript and identifies no person.
    pub speakers: Vec<String>,
    /// `None` if the provider does not report it.
    pub duration_secs: Option<f64>,
}

/// Writes recordings down.
pub trait SpeechToText: Send + Sync {
    fn name(&self) -> &str;

    /// Whether it can tell speakers apart.
    fn diarizes(&self) -> bool;

    fn transcribe<'a>(
        &'a self,
        request: &'a TranscriptionRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Transcript, VoiceError>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioFormat {
    Wav,
    Mp3,
    /// Opus in an Ogg file at 48 kHz, as messengers play it.
    Opus,
}

impl AudioFormat {
    #[must_use]
    pub const fn mime(self) -> &'static str {
        match self {
            Self::Wav => "audio/wav",
            Self::Mp3 => "audio/mpeg",
            Self::Opus => "audio/ogg",
        }
    }

    /// Whether a file starts the way this format does.
    #[must_use]
    pub fn matches(self, bytes: &[u8]) -> bool {
        match self {
            Self::Wav => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE"),
            Self::Mp3 => {
                bytes.starts_with(b"ID3")
                    || matches!(bytes, [0xff, second, ..] if second & 0xe6 == 0xe2)
            }
            // The first page holds nothing but this header.
            Self::Opus => bytes.starts_with(b"OggS") && bytes.get(28..36) == Some(b"OpusHead"),
        }
    }
}

/// Words to say aloud.
#[derive(Clone, Debug, PartialEq)]
pub struct SpeechRequest {
    pub text: String,
    /// The provider's own name for a voice. `None` takes the adapter's
    /// default. One without a default refuses the request.
    pub voice: Option<String>,
    pub format: AudioFormat,
    /// 1.0 is the normal pace. `None` leaves it to the provider.
    pub speed: Option<f32>,
    /// How to say it, in plain words. A provider without such a setting
    /// refuses the request before it sends anything.
    pub instructions: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioClip {
    pub bytes: Vec<u8>,
    pub mime: String,
}

impl AudioClip {
    /// # Errors
    /// Fails if the file is not in this format.
    pub fn new(bytes: Vec<u8>, format: AudioFormat) -> Result<Self, VoiceError> {
        if !format.matches(&bytes) {
            return Err(VoiceError::Broken);
        }
        Ok(Self {
            bytes,
            mime: format.mime().into(),
        })
    }
}

/// Says words aloud.
pub trait TextToSpeech: Send + Sync {
    fn name(&self) -> &str;

    fn speak<'a>(
        &'a self,
        request: &'a SpeechRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<AudioClip, VoiceError>>;
}

/// Why there is no recording or transcript. The texts are fixed, so nothing
/// that was said and nothing from a provider reaches a log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceError {
    /// Nothing was sent, because this adapter cannot do what was asked.
    Unsupported(&'static str),
    Cancelled,
    /// The key is wrong, or the account may not do this or has no credit.
    Access,
    /// The provider refused this request. Another attempt ends the same way.
    Rejected,
    /// Too many requests. The provider may say how long to wait.
    Limited {
        after: Option<Duration>,
    },
    /// The provider failed or could not be reached.
    Unavailable,
    /// No answer in time. The provider may still have done the work and may
    /// charge for it.
    TimedOut,
    /// The answer cannot be used.
    Broken,
}

impl fmt::Display for VoiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unsupported(why) => why,
            Self::Cancelled => "The voice request was cancelled",
            Self::Access => "The voice provider refused the account",
            Self::Rejected => "The voice provider refused the request",
            Self::Limited { .. } => "The voice provider asks to wait",
            Self::Unavailable => "The voice provider is not available",
            Self::TimedOut => "The voice provider did not answer in time",
            Self::Broken => "The voice provider returned an invalid answer",
        })
    }
}

impl std::error::Error for VoiceError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clip_is_in_the_format_it_names() {
        let mut opus = b"OggS".to_vec();
        opus.resize(28, 0);
        opus.extend(b"OpusHead");
        let files: [(AudioFormat, &[u8]); 3] = [
            (AudioFormat::Wav, b"RIFF\0\0\0\0WAVEfmt "),
            (AudioFormat::Mp3, b"\xff\xfb\x90\0"),
            (AudioFormat::Opus, &opus),
        ];
        for (format, _) in files {
            for (other, bytes) in files {
                let clip = AudioClip::new(bytes.to_vec(), format);
                assert_eq!(clip.is_ok(), format == other, "{format:?} {other:?}");
            }
            assert_eq!(AudioClip::new(vec![], format), Err(VoiceError::Broken));
        }
        assert!(AudioFormat::Mp3.matches(b"ID3\x04"));
    }
}
