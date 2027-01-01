// SPDX-License-Identifier: AGPL-3.0-only
//! A local server stands in for each provider.
use super::*;
use psys_outlets::voice::{SpeechToText, TextToSpeech, Transcript};
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

struct Asked {
    /// The method and the address.
    line: String,
    head: String,
    body: Vec<u8>,
}

impl Asked {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A status, further header lines and a body. `None` never answers.
type Answer = Option<(u16, &'static str, Vec<u8>)>;

struct Server {
    url: String,
    asked: Arc<Mutex<Vec<Asked>>>,
}

impl Server {
    async fn start(answer: impl Fn(&Asked) -> Answer + Send + Sync + 'static) -> Self {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", socket.local_addr().unwrap());
        let asked = Arc::<Mutex<Vec<Asked>>>::default();
        let (log, answer) = (asked.clone(), Arc::new(answer));
        tokio::spawn(async move {
            while let Ok((stream, _)) = socket.accept().await {
                tokio::spawn(serve(stream, log.clone(), answer.clone()));
            }
        });
        Self { url, asked }
    }

    fn settings(&self, model: &str) -> VoiceSettings {
        VoiceSettings {
            url: self.url.clone(),
            key: "voice-key".into(),
            model: model.into(),
        }
    }

    fn lines(&self) -> Vec<String> {
        let asked = self.asked.lock().unwrap();
        asked.iter().map(|asked| asked.line.clone()).collect()
    }

    /// Wait until the server has heard this request.
    async fn hears(&self, line: &str) {
        for _ in 0..500 {
            if self.lines().iter().any(|heard| heard == line) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{line} is not in {:?}", self.lines());
    }
}

async fn serve(
    mut stream: TcpStream,
    log: Arc<Mutex<Vec<Asked>>>,
    answer: Arc<impl Fn(&Asked) -> Answer>,
) {
    let mut read = Vec::new();
    let split = loop {
        if let Some(at) = read.windows(4).position(|end| end == b"\r\n\r\n") {
            break at + 4;
        }
        if stream.read_buf(&mut read).await.unwrap_or(0) == 0 {
            return;
        }
    };
    let mut body = read.split_off(split);
    let head = String::from_utf8(read).unwrap();
    let length = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse().unwrap())
    });
    while body.len() < length.unwrap_or(0) {
        if stream.read_buf(&mut body).await.unwrap_or(0) == 0 {
            return;
        }
    }
    let line = head.lines().next().unwrap().replace(" HTTP/1.1", "");
    let asked = Asked { line, head, body };
    let reply = answer(&asked);
    log.lock().unwrap().push(asked);
    let Some((status, more, body)) = reply else {
        return std::future::pending().await;
    };
    let head = format!(
        "HTTP/1.1 {status} X\r\n{more}content-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(&body).await;
}

fn ok(body: &Value) -> Answer {
    Some((200, "", body.to_string().into_bytes()))
}

fn sound(format: AudioFormat) -> Vec<u8> {
    match format {
        AudioFormat::Wav => b"RIFF\0\0\0\0WAVEfmt ".to_vec(),
        AudioFormat::Mp3 => b"\xff\xfb\x90\0".to_vec(),
        AudioFormat::Opus => {
            let mut page = b"OggS".to_vec();
            page.resize(28, 0);
            page.extend(b"OpusHead\x01\x01\0\0");
            page.extend(48_000_u32.to_le_bytes());
            page
        }
    }
}

fn say(format: AudioFormat) -> SpeechRequest {
    SpeechRequest {
        text: "오늘 회의는 세 시예요.".into(),
        voice: None,
        format,
        speed: None,
        instructions: None,
    }
}

fn recording(languages: &[&str], diarize: bool) -> TranscriptionRequest {
    TranscriptionRequest {
        audio: Arc::from(&b"OggS\r\n--sound\0\xff"[..]),
        mime: "audio/ogg; codecs=opus".into(),
        languages: languages.iter().map(|code| (*code).into()).collect(),
        diarize,
    }
}

#[test]
fn a_provider_without_a_key_is_simply_absent() {
    let none = |_: &str| None;
    let blank = |_: &str| Some("  ".to_owned());
    assert!(CoralSpeak::open(none).unwrap().is_none());
    assert!(
        CoralListen::open(CoralListen::MODEL, blank)
            .unwrap()
            .is_none()
    );
    assert!(SonioxListen::open(none).unwrap().is_none());
    assert!(ElevenSpeak::open(blank).unwrap().is_none());

    let only = |wanted: &'static str| move |name: &str| (name == wanted).then(|| "key".to_owned());
    assert!(
        CoralSpeak::open(only("PSYCHE_KEY_CORALBRICKS_PAYG"))
            .unwrap()
            .is_some()
    );
    assert!(
        SonioxListen::open(only("PSYCHE_KEY_SONIOX"))
            .unwrap()
            .is_some()
    );
    assert!(
        ElevenSpeak::open(only("ELEVENLABS_API_KEY"))
            .unwrap()
            .is_some()
    );
    // Another region of the provider.
    let moved = |url: &'static str| {
        SonioxListen::open(move |name: &str| match name {
            "PSYCHE_KEY_SONIOX" => Some("key".into()),
            "PSYCHE_SONIOX_URL" => Some(url.into()),
            _ => None,
        })
    };
    assert!(moved("https://api.eu.soniox.example").unwrap().is_some());
    assert!(moved("http://api.eu.soniox.example").is_err());
    // A key that is there but cannot be used is a mistake to report.
    assert!(ElevenSpeak::open(|_| Some("two words".into())).is_err());
    let plain = VoiceSettings {
        url: "http://voice.example/v1".into(),
        key: "key".into(),
        model: "model".into(),
    };
    assert!(CoralSpeak::new(&plain).is_err());
}

#[tokio::test]
async fn coralbricks_speaks_and_makes_opus_at_48_khz() {
    let server = Server::start(|asked| {
        let format = match asked.json()["response_format"].as_str() {
            Some("opus") => AudioFormat::Opus,
            Some("mp3") => AudioFormat::Mp3,
            _ => AudioFormat::Wav,
        };
        Some((200, "", sound(format)))
    })
    .await;
    let voice = CoralSpeak::new(&server.settings(CoralSpeak::MODEL)).unwrap();
    let cancel = Cancel::default();
    for format in [AudioFormat::Wav, AudioFormat::Mp3, AudioFormat::Opus] {
        let clip = voice.speak(&say(format), &cancel).await.unwrap();
        assert_eq!((&*clip.mime, clip.bytes), (format.mime(), sound(format)));
    }
    let request = SpeechRequest {
        voice: Some("Ryan".into()),
        speed: Some(1.5),
        instructions: Some("다정하게".into()),
        ..say(AudioFormat::Opus)
    };
    voice.speak(&request, &cancel).await.unwrap();

    let asked = server.asked.lock().unwrap();
    assert!(asked.iter().all(|a| a.line == "POST /v1/audio/speech"
        && a.head.contains("authorization: Bearer voice-key\r\n")));
    assert_eq!(
        asked[0].json(),
        json!({"model":"qwen3-tts-value","input":"오늘 회의는 세 시예요.",
            "voice":"Sohee","response_format":"wav"})
    );
    assert_eq!(asked[2].json()["sample_rate"], 48_000);
    let full = asked[3].json();
    assert_eq!(
        (&full["voice"], &full["speed"], &full["instructions"]),
        (&json!("Ryan"), &json!(1.5), &json!("다정하게"))
    );
}

#[tokio::test]
async fn coralbricks_writes_a_recording_down() {
    let server = Server::start(|asked| {
        ok(&if asked.text().contains("cohere") {
            json!({"text":"안녕","duration":2.5})
        } else {
            json!({"text":" 안녕하세요. ","usage":{"type":"duration","seconds":3}})
        })
    })
    .await;
    let cancel = Cancel::default();
    let ears = CoralListen::new(&server.settings(CoralListen::MODEL)).unwrap();
    assert!(!ears.diarizes());
    let heard = ears.transcribe(&recording(&["ko"], false), &cancel).await;
    let expected = Transcript {
        text: "안녕하세요.".into(),
        duration_secs: Some(3.0),
        ..Transcript::default()
    };
    assert_eq!(heard, Ok(expected));
    // Two languages in one recording: the model hears for itself.
    let both = recording(&["ko", "en"], false);
    ears.transcribe(&both, &cancel).await.unwrap();
    let exact = CoralListen::new(&server.settings(CoralListen::ACCURATE)).unwrap();
    let heard = exact.transcribe(&recording(&[], false), &cancel).await;
    assert_eq!(heard.unwrap().duration_secs, Some(2.5));
    // Asking for speakers fails before anything is sent.
    let refused = ears.transcribe(&recording(&["ko"], true), &cancel).await;
    assert!(matches!(refused, Err(VoiceError::Unsupported(_))));

    let asked = server.asked.lock().unwrap();
    assert_eq!(asked.len(), 3);
    assert_eq!(asked[0].line, "POST /v1/audio/transcriptions");
    let head = &asked[0].head;
    let boundary = head
        .split("boundary=")
        .nth(1)
        .unwrap()
        .lines()
        .next()
        .unwrap();
    let mut form = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nqwen3-asr-1.7b-value\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\njson\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\nko\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.ogg\"\r\n\
         Content-Type: audio/ogg\r\n\r\n"
    )
    .into_bytes();
    form.extend(&*recording(&[], false).audio);
    form.extend(format!("\r\n--{boundary}--\r\n").into_bytes());
    assert_eq!(asked[0].body, form);
    assert!(!asked[1].text().contains("name=\"language\""));
    assert!(asked[2].text().contains("cohere-transcribe-2.0-value"));
}

#[tokio::test]
async fn elevenlabs_speaks_in_the_voice_the_host_names() {
    let server = Server::start(|asked| {
        let format = if asked.line.contains("opus_48000") {
            AudioFormat::Opus
        } else if asked.line.contains("mp3_") {
            AudioFormat::Mp3
        } else {
            AudioFormat::Wav
        };
        Some((200, "", sound(format)))
    })
    .await;
    let voice = ElevenSpeak::new(&server.settings(ElevenSpeak::MODEL)).unwrap();
    let cancel = Cancel::default();
    let named = |format| SpeechRequest {
        voice: Some("21m00Tcm4TlvDq8ikWAM".into()),
        speed: Some(1.5),
        ..say(format)
    };
    for format in [AudioFormat::Opus, AudioFormat::Mp3, AudioFormat::Wav] {
        let clip = voice.speak(&named(format), &cancel).await.unwrap();
        assert_eq!(clip.mime, format.mime());
    }
    let mut instructed = named(AudioFormat::Mp3);
    instructed.instructions = Some("whisper".into());
    let mut elsewhere = named(AudioFormat::Mp3);
    elsewhere.voice = Some("../history".into());
    for request in [say(AudioFormat::Mp3), instructed, elsewhere] {
        let refused = voice.speak(&request, &cancel).await;
        assert!(matches!(refused, Err(VoiceError::Unsupported(_))));
    }
    let asked = server.asked.lock().unwrap();
    assert_eq!(asked.len(), 3);
    assert_eq!(
        asked[0].line,
        "POST /v1/text-to-speech/21m00Tcm4TlvDq8ikWAM?output_format=opus_48000_64"
    );
    assert!(asked[0].head.contains("xi-api-key: voice-key\r\n"));
    assert!(!asked[0].head.contains("authorization"));
    assert_eq!(
        asked[0].json(),
        json!({"text":"오늘 회의는 세 시예요.","model_id":"eleven_multilingual_v2",
            "voice_settings":{"speed":1.5}})
    );
}

const FILE: &str = "84c32fc6-4fb5-4e7a-b656-b5ec70493753";
const JOB: &str = "73d4357d-cad2-4338-a60d-ec6f2044f721";

fn soniox(server: &Server) -> SonioxListen {
    SonioxListen::new(&server.settings(SonioxListen::MODEL))
        .unwrap()
        .pausing(Duration::from_millis(1))
}

/// A provider whose job passes through these states.
async fn jobs(states: &'static [&'static str]) -> Server {
    let (polls, deletions) = (AtomicUsize::new(0), AtomicUsize::new(0));
    Server::start(move |asked| {
        let job = format!("/v1/transcriptions/{JOB}");
        match asked.line.split_once(' ').unwrap() {
            ("POST", "/v1/files") => Some((201, "", json!({"id":FILE}).to_string().into())),
            ("POST", "/v1/transcriptions") => Some((
                201,
                "",
                json!({"id":JOB,"status":"queued"}).to_string().into(),
            )),
            ("GET", path) if path == job => {
                let at = polls.fetch_add(1, Ordering::SeqCst).min(states.len() - 1);
                match states[at] {
                    "limited" => Some((429, "retry-after: 0\r\n", vec![])),
                    "down" => Some((503, "", vec![])),
                    state => ok(&json!({"id":JOB,"status":state,"audio_duration_ms":4200})),
                }
            }
            ("GET", _) => ok(
                &json!({"id":JOB,"text":"안녕하세요. Hello team. 네.","tokens":[
                    {"text":"안녕","start_ms":100,"end_ms":400,"speaker":"2"},
                    {"text":"하세요.","start_ms":400,"end_ms":900,"speaker":"2"},
                    {"text":" Hello","start_ms":1200,"end_ms":1500,"speaker":"1"},
                    {"text":" team.","start_ms":1500,"end_ms":2000,"speaker":"1"},
                    {"text":" 네.","start_ms":2500,"end_ms":2800,"speaker":"2"},
                ]}),
            ),
            // A job that still runs cannot be deleted at first.
            ("DELETE", path) if path == job && deletions.fetch_add(1, Ordering::SeqCst) == 0 => {
                Some((409, "", vec![]))
            }
            _ => Some((204, "", vec![])),
        }
    })
    .await
}

#[tokio::test]
async fn soniox_tells_who_says_what_and_keeps_nothing() {
    let server = jobs(&["queued", "limited", "down", "processing", "completed"]).await;
    let heard = soniox(&server)
        .transcribe(&recording(&["ko", "en"], true), &Cancel::default())
        .await
        .unwrap();
    assert_eq!(heard.text, "안녕하세요. Hello team. 네.");
    assert_eq!(heard.speakers, ["speaker_1", "speaker_2"]);
    assert_eq!(heard.duration_secs, Some(4.2));
    let said: Vec<_> = heard
        .segments
        .iter()
        .map(|s| {
            (
                s.speaker.as_deref().unwrap(),
                &*s.text,
                s.start_secs,
                s.end_secs,
            )
        })
        .collect();
    assert_eq!(
        said,
        [
            ("speaker_1", "안녕하세요.", 0.1, 0.9),
            ("speaker_2", "Hello team.", 1.2, 2.0),
            ("speaker_1", "네.", 2.5, 2.8),
        ]
    );
    let lines = server.lines();
    let count = |line: String| lines.iter().filter(|heard| **heard == line).count();
    assert_eq!(count(format!("DELETE /v1/files/{FILE}")), 1);
    assert_eq!(count(format!("DELETE /v1/transcriptions/{JOB}")), 2);
    let asked = server.asked.lock().unwrap();
    assert!(asked[0].text().contains("filename=\"audio.ogg\""));
    assert_eq!(
        asked[1].json(),
        json!({"model":"stt-async-v6","file_id":FILE,
            "enable_speaker_diarization":true,"language_hints":["ko","en"]})
    );
    assert!(
        asked
            .iter()
            .all(|a| a.head.contains("authorization: Bearer voice-key\r\n"))
    );
}

#[tokio::test]
async fn soniox_deletes_the_recording_after_a_failure_a_timeout_and_a_cancel() {
    let request = recording(&["ko"], true);
    let gone = [
        format!("DELETE /v1/files/{FILE}"),
        format!("DELETE /v1/transcriptions/{JOB}"),
    ];

    let server = jobs(&["error"]).await;
    let failed = soniox(&server)
        .transcribe(&request, &Cancel::default())
        .await;
    assert_eq!(failed, Err(VoiceError::Rejected));
    for line in &gone {
        server.hears(line).await;
    }

    let server = jobs(&["processing"]).await;
    let slow = soniox(&server).waiting(Duration::from_millis(300));
    let late = slow.transcribe(&request, &Cancel::default()).await;
    assert_eq!(late, Err(VoiceError::TimedOut));
    for line in &gone {
        server.hears(line).await;
    }

    let server = jobs(&["processing"]).await;
    let (ears, cancel) = (soniox(&server), Cancel::default());
    let stop = async {
        server.hears(&format!("GET /v1/transcriptions/{JOB}")).await;
        cancel.cancel();
    };
    let (stopped, ()) = tokio::join!(ears.transcribe(&request, &cancel), stop);
    assert_eq!(stopped, Err(VoiceError::Cancelled));
    for line in &gone {
        server.hears(line).await;
    }
}

#[tokio::test]
async fn a_failed_status_says_what_to_do_and_is_never_repeated() {
    let quota = br#"{"error":{"code":"insufficient_quota"}}"#;
    let cases: [(u16, &str, &[u8], VoiceError); 9] = [
        (400, "", b"", VoiceError::Rejected),
        (401, "", b"", VoiceError::Access),
        (402, "", b"", VoiceError::Access),
        (404, "", b"", VoiceError::Rejected),
        (
            429,
            "retry-after: 7\r\n",
            b"",
            VoiceError::Limited {
                after: Some(Duration::from_secs(7)),
            },
        ),
        (429, "", b"", VoiceError::Limited { after: None }),
        (429, "", quota, VoiceError::Access),
        (503, "", b"", VoiceError::Unavailable),
        // A success without sound or words.
        (200, "", b"{}", VoiceError::Broken),
    ];
    for (status, head, body, expected) in cases {
        let server = Server::start(move |_| Some((status, head, body.to_vec()))).await;
        let cancel = Cancel::default();
        let coral = CoralSpeak::new(&server.settings(CoralSpeak::MODEL)).unwrap();
        let eleven = ElevenSpeak::new(&server.settings(ElevenSpeak::MODEL)).unwrap();
        let mut request = say(AudioFormat::Opus);
        request.voice = Some("Sohee".into());
        let spoken = coral.speak(&request, &cancel).await;
        assert_eq!(spoken, Err(expected.clone()), "{status}");
        let spoken = eleven.speak(&request, &cancel).await;
        assert_eq!(spoken, Err(expected.clone()), "{status}");
        let coral = CoralListen::new(&server.settings(CoralListen::MODEL)).unwrap();
        let heard = coral.transcribe(&recording(&[], false), &cancel).await;
        assert_eq!(heard, Err(expected.clone()), "{status}");
        let heard = soniox(&server)
            .transcribe(&recording(&[], true), &cancel)
            .await;
        assert_eq!(heard, Err(expected), "{status}");
        assert_eq!(server.lines().len(), 4);
    }
}

#[tokio::test]
async fn silence_and_a_cancel_end_the_wait() {
    let server = Server::start(|_| None).await;
    let voice = CoralSpeak::new(&server.settings(CoralSpeak::MODEL)).unwrap();
    let request = say(AudioFormat::Mp3);
    let hurried = voice.clone().waiting(Duration::from_millis(50));
    let late = hurried.speak(&request, &Cancel::default()).await;
    assert_eq!(late, Err(VoiceError::TimedOut));

    let cancel = Cancel::default();
    let stop = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
    };
    let (stopped, ()) = tokio::join!(voice.speak(&request, &cancel), stop);
    assert_eq!(stopped, Err(VoiceError::Cancelled));
    let before = server.lines().len();
    let stopped = voice.speak(&request, &cancel).await;
    assert_eq!(stopped, Err(VoiceError::Cancelled));
    assert_eq!(server.lines().len(), before);

    // Nobody listens on a port that was just given back.
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut settings = server.settings(CoralSpeak::MODEL);
    settings.url = format!("http://{}", socket.local_addr().unwrap());
    drop(socket);
    let voice = CoralSpeak::new(&settings).unwrap();
    let unreachable = voice.speak(&request, &Cancel::default()).await;
    assert_eq!(unreachable, Err(VoiceError::Unavailable));
}

#[tokio::test]
async fn what_is_too_large_or_unknown_is_never_sent() {
    let server = Server::start(|_| Some((200, "", vec![0; MAX_AUDIO + 1]))).await;
    let cancel = Cancel::default();
    let voice = CoralSpeak::new(&server.settings(CoralSpeak::MODEL)).unwrap();
    let huge = voice.speak(&say(AudioFormat::Wav), &cancel).await;
    assert_eq!(huge, Err(VoiceError::Unavailable));
    let sent = server.lines().len();

    let ears = SonioxListen::new(&server.settings(SonioxListen::MODEL)).unwrap();
    let with = |audio: Vec<u8>, mime: &str, language: &str| TranscriptionRequest {
        audio: audio.into(),
        mime: mime.into(),
        ..recording(&[language], false)
    };
    for request in [
        with(vec![], "audio/ogg", "ko"),
        with(vec![0; MAX_AUDIO + 1], "audio/ogg", "ko"),
        with(vec![0], "application/pdf", "ko"),
        with(vec![0], "audio/ogg\r\nx: y", "ko"),
        with(vec![0], "audio/ogg", "ko\r\n"),
    ] {
        let refused = ears.transcribe(&request, &cancel).await;
        assert!(matches!(refused, Err(VoiceError::Unsupported(_))));
    }
    for (text, speed) in [
        (" ".to_owned(), None),
        ("가".repeat(4097), None),
        ("네".into(), Some(0.0)),
    ] {
        let request = SpeechRequest {
            text,
            speed,
            ..say(AudioFormat::Mp3)
        };
        let refused = voice.speak(&request, &cancel).await;
        assert!(matches!(refused, Err(VoiceError::Unsupported(_))));
    }
    assert_eq!(server.lines().len(), sent);
}

#[tokio::test]
async fn a_failing_deletion_does_not_hold_the_transcript_back() {
    let server = Server::start(|asked| match asked.line.split_once(' ').unwrap() {
        ("DELETE", _) => Some((503, "", vec![])),
        ("GET", path) if path.ends_with("/transcript") => ok(&json!({"text":"네.","tokens":[]})),
        _ => ok(&json!({"id":JOB,"status":"completed"})),
    })
    .await;
    let ears = soniox(&server).pausing(Duration::from_millis(200));
    let started = std::time::Instant::now();
    let heard = ears
        .transcribe(&recording(&[], false), &Cancel::default())
        .await;
    assert_eq!(heard.unwrap().text, "네.");
    // All tries together would take over twenty seconds.
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_while_the_job_begins_still_deletes_the_job() {
    let cancel = Cancel::default();
    let stop = cancel.clone();
    let server = Server::start(move |asked| {
        if asked.line == "POST /v1/transcriptions" {
            // The caller leaves before this answer arrives.
            stop.cancel();
            std::thread::sleep(Duration::from_millis(100));
            return ok(&json!({"id":JOB,"status":"queued"}));
        }
        ok(&json!({"id":FILE}))
    })
    .await;
    let ears = soniox(&server);
    let heard = ears.transcribe(&recording(&[], true), &cancel).await;
    assert_eq!(heard, Err(VoiceError::Cancelled));
    server.hears(&format!("DELETE /v1/files/{FILE}")).await;
    server
        .hears(&format!("DELETE /v1/transcriptions/{JOB}"))
        .await;
}
