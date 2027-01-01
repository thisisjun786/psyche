// SPDX-License-Identifier: AGPL-3.0-only
//! Which services write recordings down and say answers aloud. Both are
//! optional. Without a key, or with a wrong setting, everything stays text.
use crate::accessory::set;
use psys_model::voice::{CoralListen, CoralSpeak, ElevenSpeak, SonioxListen};
use psys_outlets::{
    Cancel,
    voice::{
        AudioClip, AudioFormat, SpeechRequest, SpeechToText, TextToSpeech, TranscriptionRequest,
        VoiceError,
    },
};
use std::{ffi::OsString, sync::Arc, time::Duration};

const LISTEN: &str = "PSYCHE_VOICE_LISTEN";
const SPEAK: &str = "PSYCHE_VOICE_SPEAK";
const CORAL_VOICE: &str = "PSYCHE_CORALBRICKS_VOICE";
const ELEVEN_VOICE: &str = "PSYCHE_ELEVENLABS_VOICE";
/// Later messages of the chat wait for the transcript.
const LISTENS_WITHIN: Duration = Duration::from_secs(120);
/// The answer waits as text for so long.
const SPEAKS_WITHIN: Duration = Duration::from_secs(60);

struct Speaker {
    service: Arc<dyn TextToSpeech>,
    /// `None` takes the default of the service.
    voice: Option<String>,
}

#[derive(Default)]
pub(crate) struct Voice {
    listen: Option<Arc<dyn SpeechToText>>,
    speak: Option<Speaker>,
}

fn listener(
    env: &impl Fn(&str) -> Option<OsString>,
) -> Result<Option<Arc<dyn SpeechToText>>, String> {
    let lookup = |name: &str| set(env, name);
    let coral = |model: &str| -> Result<Option<Arc<dyn SpeechToText>>, String> {
        let found = CoralListen::open(model, lookup).map_err(|e| e.0)?;
        Ok(found.map(|found| Arc::new(found.waiting(LISTENS_WITHIN)) as _))
    };
    let soniox = || -> Result<Option<Arc<dyn SpeechToText>>, String> {
        let found = SonioxListen::open(lookup).map_err(|e| e.0)?;
        Ok(found.map(|found| Arc::new(found.waiting(LISTENS_WITHIN)) as _))
    };
    let chosen = lookup(LISTEN);
    let found = match chosen.as_deref() {
        Some("off") => return Ok(None),
        None => {
            return Ok(match coral(CoralListen::MODEL)? {
                None => soniox()?,
                found => found,
            });
        }
        Some("soniox") => soniox()?,
        Some(model @ (CoralListen::MODEL | CoralListen::ACCURATE)) => coral(model)?,
        Some(_) => {
            return Err(format!(
                "{LISTEN} takes {}, {}, soniox or off",
                CoralListen::MODEL,
                CoralListen::ACCURATE
            ));
        }
    };
    let missing = || format!("there is no key for the service in {LISTEN}");
    found.ok_or_else(missing).map(Some)
}

fn speaker(env: &impl Fn(&str) -> Option<OsString>) -> Result<Option<Speaker>, String> {
    let lookup = |name: &str| set(env, name);
    let coral = || -> Result<Option<Speaker>, String> {
        let found = CoralSpeak::open(lookup).map_err(|e| e.0)?;
        Ok(found.map(|found| Speaker {
            service: Arc::new(found.waiting(SPEAKS_WITHIN)),
            voice: lookup(CORAL_VOICE),
        }))
    };
    let eleven = || -> Result<Option<Speaker>, String> {
        let Some(found) = ElevenSpeak::open(lookup).map_err(|e| e.0)? else {
            return Ok(None);
        };
        let voice = lookup(ELEVEN_VOICE)
            .ok_or_else(|| format!("ElevenLabs needs the ID of a voice in {ELEVEN_VOICE}"))?;
        Ok(Some(Speaker {
            service: Arc::new(found.waiting(SPEAKS_WITHIN)),
            voice: Some(voice),
        }))
    };
    let found = match lookup(SPEAK).as_deref() {
        Some("off") => return Ok(None),
        None => {
            return Ok(match coral()? {
                None => eleven()?,
                found => found,
            });
        }
        Some("coralbricks") => coral()?,
        Some("elevenlabs") => eleven()?,
        Some(_) => return Err(format!("{SPEAK} takes coralbricks, elevenlabs or off")),
    };
    let missing = || format!("there is no key for the service in {SPEAK}");
    found.ok_or_else(missing).map(Some)
}

impl Voice {
    /// A wrong setting turns off only what it is about, and `warn` hears why.
    pub fn open(env: impl Fn(&str) -> Option<OsString>, warn: impl Fn(&str)) -> Self {
        let told = |cause: String| warn(&format!("voice: {cause}. Going on without it"));
        Self {
            listen: listener(&env).map_err(told).unwrap_or_default(),
            speak: speaker(&env).map_err(told).unwrap_or_default(),
        }
    }

    pub const fn listens(&self) -> bool {
        self.listen.is_some()
    }

    pub const fn speaks(&self) -> bool {
        self.speak.is_some()
    }

    /// The words of a recording in Ogg. `None` if nothing writes them down.
    pub async fn words(&self, recording: &[u8]) -> Option<Result<String, VoiceError>> {
        let request = TranscriptionRequest {
            audio: recording.into(),
            mime: AudioFormat::Opus.mime().into(),
            languages: Vec::new(),
            diarize: false,
        };
        let cancel = Cancel::default();
        let done = self.listen.as_ref()?.transcribe(&request, &cancel).await;
        Some(done.map(|transcript| transcript.text))
    }

    /// The text as a voice message. `None` if nothing says it.
    pub async fn say(&self, text: &str) -> Option<Result<AudioClip, VoiceError>> {
        let Speaker { service, voice } = self.speak.as_ref()?;
        let request = SpeechRequest {
            text: text.into(),
            voice: voice.clone(),
            format: AudioFormat::Opus,
            speed: None,
            instructions: None,
        };
        Some(service.speak(&request, &Cancel::default()).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// The names of the two services and what was wrong.
    fn open(settings: &[(&str, &str)]) -> (Option<String>, Option<String>, Vec<String>) {
        let told = RefCell::new(Vec::new());
        let env = |name: &str| {
            let found = settings.iter().find(|(known, _)| *known == name);
            found.map(|(_, value)| value.into())
        };
        let voice = Voice::open(env, |line| told.borrow_mut().push(line.to_owned()));
        let listen = voice.listen.map(|listen| listen.name().to_owned());
        let speak = voice.speak.map(|speak| speak.service.name().to_owned());
        (listen, speak, told.into_inner())
    }

    #[test]
    fn a_key_is_enough_and_a_choice_wins() {
        const CORAL: (&str, &str) = ("PSYCHE_KEY_CORALBRICKS_PAYG", "a");
        const SONIOX: (&str, &str) = ("SONIOX_API_KEY", "b");
        const ELEVEN: (&str, &str) = ("ELEVENLABS_API_KEY", "c");
        let named = |settings: &[(&str, &str)], listen: Option<&str>, speak: Option<&str>| {
            let (heard, said, told) = open(settings);
            assert_eq!((heard.as_deref(), said.as_deref()), (listen, speak));
            assert!(told.is_empty(), "{told:?}");
        };
        named(&[], None, None);
        let (coral, soniox) = (Some(CoralListen::MODEL), Some(SonioxListen::MODEL));
        let (sohee, eleven) = (Some(CoralSpeak::MODEL), Some(ElevenSpeak::MODEL));
        let voice = (ELEVEN_VOICE, "abc");
        named(&[CORAL, SONIOX, ELEVEN, voice], coral, sohee);
        named(&[SONIOX, ELEVEN, voice], soniox, eleven);
        let chosen = [(LISTEN, "soniox"), (SPEAK, "elevenlabs")];
        let all = [CORAL, SONIOX, ELEVEN, voice, chosen[0], chosen[1]];
        named(&all, soniox, eleven);
        let accurate = CoralListen::ACCURATE;
        named(&[CORAL, (LISTEN, accurate)], Some(accurate), sohee);
        named(&[CORAL, (LISTEN, "off"), (SPEAK, "off")], None, None);
    }

    #[test]
    fn a_wrong_setting_turns_off_only_its_own_half() {
        let coral = ("PSYCHE_KEY_CORALBRICKS_PAYG", "secret-key");
        for (wrong, listens, speaks) in [
            ((LISTEN, "whisper"), false, true),
            ((LISTEN, "soniox"), false, true),
            ((SPEAK, "Sohee"), true, false),
            ((SPEAK, "elevenlabs"), true, false),
        ] {
            let (listen, speak, told) = open(&[coral, wrong]);
            assert_eq!((listen.is_some(), speak.is_some()), (listens, speaks));
            assert!(told.len() == 1 && !told[0].contains("secret"), "{told:?}");
        }
        let (_, speak, told) = open(&[("ELEVENLABS_API_KEY", "secret-key")]);
        assert!(
            speak.is_none() && told[0].contains(ELEVEN_VOICE),
            "{told:?}"
        );
    }
}
