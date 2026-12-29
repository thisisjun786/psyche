// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! An optional delivery cue for the person's own session. It touches wording
//! only. Work, decisions and delegated workers never see it.
use psyche_behavior::adaptation::{Mood, Phrasing};
use psyche_outlets::{
    BoxFuture,
    outlets::{Cx, Heard, HeardIn, Plug, PlugError},
};
use psyche_types::{Note, Seen, SessionKey};

pub(crate) fn mood(name: &str) -> Option<Mood> {
    match name {
        "neutral" => Some(Mood::Neutral),
        "cheerful" => Some(Mood::Cheerful),
        "subdued" => Some(Mood::Subdued),
        _ => None,
    }
}

pub(crate) struct Tone {
    pub db: psyche_record::Sessions,
    pub key: SessionKey,
    pub mood: Mood,
}

impl Plug<Heard> for Tone {
    fn name(&self) -> &str {
        "pieria.tone"
    }

    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            if input.session != self.key.name {
                return Ok(vec![]);
            }
            let phrasing = Phrasing {
                owner: &self.key.owner,
                voice: "Keep the voice from your instructions.",
                mood: self.mood,
            };
            let Some(text) = phrasing.render(&input.owner) else {
                return Ok(vec![]);
            };
            let number = super::message_number(&self.db, &self.key).map_err(PlugError)?;
            Ok(vec![Note {
                text: format!("For the answer to message {number}:\n{text}"),
                from: vec![],
                seen: Seen::ModelOnly,
            }])
        })
    }
}
