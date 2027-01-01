// SPDX-License-Identifier: AGPL-3.0-only
//! Soniox transcripts with speakers. The recording is uploaded, written down
//! in the background and then deleted there, whatever the outcome.
use super::{Line, MAX_JSON, VoiceSettings, file, form, found, until};
use psys_outlets::{
    BoxFuture, Cancel, PortError,
    voice::{Segment, SpeechToText, Transcript, TranscriptionRequest, VoiceError},
};
use reqwest::{Method, header::CONTENT_TYPE};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    sync::oneshot::{self, error::TryRecvError},
    time::Instant,
};

const URL: &str = "https://api.soniox.com";
const PLACE: &str = "PSYCHE_SONIOX_URL";
const KEYS: [&str; 2] = ["PSYCHE_KEY_SONIOX", "SONIOX_API_KEY"];
const JOBS: &str = "transcriptions";
/// How often a deletion is tried. A job cannot be deleted while it runs.
const DELETIONS: u32 = 7;
/// How long an answer waits for the deletion.
const GRACE: Duration = Duration::from_secs(3);

#[derive(Clone)]
pub struct SonioxListen {
    line: Line,
    /// From the upload to the transcript.
    whole: Duration,
    pause: Duration,
}

impl SonioxListen {
    pub const MODEL: &'static str = "stt-async-v6";

    /// # Errors
    /// Fails if a setting is invalid or the key cannot be read.
    pub fn new(settings: &VoiceSettings) -> Result<Self, PortError> {
        Ok(Self {
            line: Line::open(settings)?,
            whole: Duration::from_secs(600),
            pause: Duration::from_secs(1),
        })
    }

    /// `None` without a key. `lookup` finds a key by its name.
    ///
    /// # Errors
    /// Fails if there is a key that cannot be used.
    pub fn open(lookup: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, PortError> {
        let settings = found(&KEYS, PLACE, lookup, URL, Self::MODEL);
        settings.as_ref().map(Self::new).transpose()
    }

    /// The longest a transcript may take from the upload on. Deleting the
    /// recording can add a few seconds.
    #[must_use]
    pub const fn waiting(mut self, whole: Duration) -> Self {
        self.whole = whole;
        self
    }

    #[cfg(test)]
    pub(super) const fn pausing(mut self, pause: Duration) -> Self {
        self.pause = pause;
        self
    }

    /// Runs on its own, so that an upload whose caller left is still deleted.
    async fn work(
        self,
        request: TranscriptionRequest,
        limit: Instant,
        mut left: oneshot::Receiver<()>,
    ) -> Done {
        let file = file(&request)?;
        let call = self.line.bearer(Method::POST, &["files"]);
        let call = form::upload(call, &[], file, &request.audio)?;
        let reply = self.line.send(call, MAX_JSON).await?;
        let uploaded = id(&reply.json())?;
        // Like the upload, this is not cut off: a job whose name never arrived
        // could not be deleted.
        let job = if left.try_recv() == Err(TryRecvError::Empty) {
            self.begin(&request, &uploaded).await
        } else {
            Err(VoiceError::Cancelled)
        };
        let (job, done) = match job {
            Ok(job) => {
                let done = tokio::select! {
                    biased;
                    _ = &mut left => Err(VoiceError::Cancelled),
                    done = tokio::time::timeout_at(limit, self.written(&job)) => {
                        done.unwrap_or(Err(VoiceError::TimedOut))
                    }
                };
                (Some(job), done)
            }
            Err(error) => (None, Err(error)),
        };
        // A queued job without its file fails by itself.
        let cleaning = tokio::spawn(async move {
            self.delete(&["files", &uploaded]).await;
            if let Some(job) = job {
                self.delete(&[JOBS, &job]).await;
            }
        });
        // A process may end as soon as it has its answer. A deletion that
        // takes longer goes on without holding the answer back.
        let _ = tokio::time::timeout(GRACE, cleaning).await;
        done
    }

    async fn begin(
        &self,
        request: &TranscriptionRequest,
        uploaded: &str,
    ) -> Result<String, VoiceError> {
        let mut body = json!({
            "model":self.line.model,
            "file_id":uploaded,
            "enable_speaker_diarization":request.diarize,
        });
        if !request.languages.is_empty() {
            body["language_hints"] = json!(request.languages);
        }
        let call = self.line.bearer(Method::POST, &[JOBS]);
        let call = call
            .header(CONTENT_TYPE, "application/json")
            .body(body.to_string());
        id(&self.line.send(call, MAX_JSON).await?.json())
    }

    async fn written(&self, job: &str) -> Done {
        let state = loop {
            tokio::time::sleep(self.pause).await;
            let call = self.line.bearer(Method::GET, &[JOBS, job]);
            let state = match self.line.send(call, MAX_JSON).await {
                Ok(reply) => reply.json(),
                // Asking again costs nothing, and the caller sets the limit.
                Err(VoiceError::Limited { after }) => {
                    tokio::time::sleep(after.unwrap_or(self.pause * 5)).await;
                    continue;
                }
                Err(VoiceError::Unavailable | VoiceError::TimedOut) => continue,
                Err(error) => return Err(error),
            };
            match state["status"].as_str() {
                Some("queued" | "processing") => {}
                Some("completed") => break state,
                Some("error") => return Err(VoiceError::Rejected),
                _ => return Err(VoiceError::Broken),
            }
        };
        let call = self.line.bearer(Method::GET, &[JOBS, job, "transcript"]);
        let body = self.line.send(call, MAX_JSON).await?.json();
        read(&body, &state).ok_or(VoiceError::Broken)
    }

    /// Without success the provider deletes it after thirty days.
    async fn delete(&self, parts: &[&str]) {
        for attempt in 0..DELETIONS {
            let sent = self
                .line
                .send(self.line.bearer(Method::DELETE, parts), 1 << 16);
            match sent.await {
                Ok(_) | Err(VoiceError::Access) => return,
                // Rejected also means that the job still runs.
                Err(_) => tokio::time::sleep(self.pause * 2_u32.pow(attempt)).await,
            }
        }
    }
}

type Done = Result<Transcript, VoiceError>;

impl SpeechToText for SonioxListen {
    fn name(&self) -> &str {
        &self.line.model
    }

    fn diarizes(&self) -> bool {
        true
    }

    fn transcribe<'a>(
        &'a self,
        request: &'a TranscriptionRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Transcript, VoiceError>> {
        Box::pin(async move {
            file(request)?;
            if !request.languages.iter().all(|code| form::language(code)) {
                return Err(VoiceError::Unsupported("A language code is invalid"));
            }
            if cancel.is_cancelled() {
                return Err(VoiceError::Cancelled);
            }
            let limit = Instant::now() + self.whole;
            // Dropping this end tells the work that nobody waits any more.
            let (_here, left) = oneshot::channel();
            let work = tokio::spawn(self.clone().work(request.clone(), limit, left));
            until(cancel, async {
                match tokio::time::timeout_at(limit + GRACE, work).await {
                    Ok(Ok(done)) => done,
                    Ok(Err(_)) => Err(VoiceError::Unavailable),
                    Err(_) => Err(VoiceError::TimedOut),
                }
            })
            .await
        })
    }
}

/// The provider's name for a file or job, which becomes part of an address.
fn id(body: &Value) -> Result<String, VoiceError> {
    let id = body["id"].as_str().unwrap_or_default();
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    if !(1..=100).contains(&id.len()) || !id.bytes().all(plain) {
        return Err(VoiceError::Broken);
    }
    Ok(id.into())
}

/// Join the tokens, which are parts of words, into what each person says.
fn read(body: &Value, state: &Value) -> Option<Transcript> {
    let mut transcript = Transcript {
        text: body["text"].as_str()?.trim().to_owned(),
        duration_secs: state["audio_duration_ms"].as_f64().map(|ms| ms / 1000.0),
        ..Transcript::default()
    };
    // The provider's own labels, in the order of `speakers`.
    let mut labels: Vec<&str> = Vec::new();
    for token in body["tokens"].as_array()? {
        let text = token["text"].as_str()?;
        let start_secs = token["start_ms"].as_f64()? / 1000.0;
        let end_secs = token["end_ms"].as_f64()? / 1000.0;
        let speaker = token["speaker"].as_str().map(|label| {
            let known = labels.iter().position(|known| *known == label);
            let at = known.unwrap_or_else(|| {
                labels.push(label);
                transcript
                    .speakers
                    .push(format!("speaker_{}", labels.len()));
                labels.len() - 1
            });
            transcript.speakers[at].clone()
        });
        match transcript.segments.last_mut() {
            Some(last) if last.speaker == speaker => {
                last.text.push_str(text);
                last.end_secs = end_secs;
            }
            _ => transcript.segments.push(Segment {
                text: text.into(),
                speaker,
                start_secs,
                end_secs,
            }),
        }
    }
    for segment in &mut transcript.segments {
        segment.text = segment.text.trim().into();
    }
    transcript
        .segments
        .retain(|segment| !segment.text.is_empty());
    Some(transcript)
}
