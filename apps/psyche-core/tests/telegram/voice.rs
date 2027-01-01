// SPDX-License-Identifier: AGPL-3.0-only
//! Voice messages in both directions, with a speech service on this computer.
use super::*;

/// A speech service. An empty answer means that it is down.
#[derive(Default)]
struct Spoken {
    /// What the next recordings say.
    words: Mutex<String>,
    mute: AtomicBool,
    hangs: AtomicBool,
    asked: Mutex<Vec<(String, String)>>,
}

fn opus() -> Vec<u8> {
    let mut file = b"OggS".to_vec();
    file.resize(28, 0);
    file.extend(b"OpusHead the answer");
    file
}

fn service() -> (Arc<Spoken>, String) {
    let spoken = Arc::new(Spoken::default());
    let shared = spoken.clone();
    let url = http(move |path, body| {
        let asked = (path.to_owned(), body.to_owned());
        shared.asked.lock().unwrap().push(asked);
        let down = (503, "application/json", b"{}".to_vec());
        match path {
            "/v1/audio/transcriptions" => match shared.words.lock().unwrap().as_str() {
                "" => down,
                words => {
                    let body = json!({"text": words}).to_string().into_bytes();
                    (200, "application/json", body)
                }
            },
            "/v1/audio/speech" if shared.hangs.load(Ordering::SeqCst) => {
                std::thread::sleep(LIMIT);
                (CUT, "", vec![])
            }
            "/v1/audio/speech" if !shared.mute.load(Ordering::SeqCst) => (200, "audio/ogg", opus()),
            _ => down,
        }
    });
    (spoken, url)
}

fn start(root: &Path, telegram: &Telegram, model: &str, service: Option<&str>) -> Psyche {
    let mut command = command(root, telegram, model);
    if let Some(url) = service {
        command
            .env("PSYCHE_KEY_CORALBRICKS_PAYG", "test-only-voice")
            .env("PSYCHE_CORALBRICKS_VOICE_URL", url);
    }
    let child = command
        .args(["--allow-user", &OWNER.to_string()])
        .spawn()
        .unwrap();
    Psyche { child }
}

/// Send a voice message and return how many calls came before it.
fn say(telegram: &Telegram) -> usize {
    let recording = b"OggS\0\x02 a voice".to_vec();
    let mut files = telegram.shared.files.lock().unwrap();
    files.insert("voice".into(), recording);
    drop(files);
    let after = telegram.calls().len();
    telegram.give(
        &private(),
        json!({"message_id": 4, "voice": {"file_id": "voice", "mime_type": "audio/ogg"}}),
    );
    after
}

fn write(telegram: &Telegram, text: &str) -> usize {
    let after = telegram.calls().len();
    telegram.write(OWNER, &private(), text);
    after
}

/// Wait for a voice message of the bot.
fn voice(telegram: &Telegram, after: usize) -> usize {
    let (after, call) = telegram.call(after, "voice message", |method, _| method == "sendVoice");
    let raw = call["raw"].as_str().unwrap();
    for part in [
        "name=\"chat_id\"\r\n\r\n5\r\n",
        "name=\"voice\"",
        "OpusHead the answer",
    ] {
        assert!(raw.contains(part), "{raw}");
    }
    after
}

fn sent(telegram: &Telegram, method: &str) -> usize {
    let calls = telegram.calls();
    calls.iter().filter(|(name, _)| name == method).count()
}

/// A model that repeats the words of the last message.
fn echo() -> String {
    model(|request| {
        let last = last(request);
        let known = [
            "three jars",
            "count the plums",
            "show the code",
            "and again",
        ];
        let asked = known.iter().find(|words| last.contains(**words));
        let asked = asked.copied().unwrap_or("nothing");
        let marked = last.contains("[Voice message voice-4.ogg, written down by a service.");
        says(&match asked {
            "show the code" => "Here it is:\n\n```sh\nls jars\n```".into(),
            asked => format!("You asked for {asked}, spoken {marked}"),
        })
    })
}

#[test]
fn a_voice_message_is_written_down_and_answered_as_the_chat_prefers() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let (spoken, url) = service();
    let model = echo();
    let psyche = start(root.path(), &telegram, &model, Some(&url));
    *spoken.words.lock().unwrap() = "three jars".into();

    // Text is the default.
    let after = say(&telegram);
    telegram.text(after, "Heard: three jars");
    telegram.text(after, "You asked for three jars, spoken true");
    assert_eq!(sent(&telegram, "sendVoice"), 0);
    {
        let asked = spoken.asked.lock().unwrap();
        assert!(asked.len() == 1 && asked[0].1.contains("a voice"));
        assert!(asked[0].1.contains("qwen3-asr-1.7b-value"));
    }

    // One answer aloud leaves the setting alone.
    let after = write(&telegram, "/voice count the plums");
    voice(&telegram, after);
    let after = write(&telegram, "count the plums");
    telegram.text(after, "You asked for count the plums, spoken false");

    let after = write(&telegram, "/voice audio");
    telegram.text(after, "voice messages now");
    voice(&telegram, say(&telegram));
    {
        let asked = spoken.asked.lock().unwrap();
        let (path, body) = asked.last().unwrap();
        let body: Value = serde_json::from_str(body).unwrap();
        assert_eq!(path, "/v1/audio/speech");
        assert_eq!(body["input"], "You asked for three jars, spoken true");
        assert_eq!(
            (
                &body["voice"],
                &body["response_format"],
                &body["sample_rate"]
            ),
            (&json!("Sohee"), &json!("opus"), &json!(48_000))
        );
    }
    // Code is for the eyes, so the text comes too.
    let after = write(&telegram, "show the code");
    let (after, _) = telegram.text(after, "ls jars");
    voice(&telegram, after);
    psyche.stop();

    // The choice survives a restart, and a new session.
    let psyche = start(root.path(), &telegram, &model, Some(&url));
    let after = write(&telegram, "/new");
    telegram.text(after, "New session");
    let after = write(&telegram, "and again");
    voice(&telegram, after);
    // The answer came only once.
    let text = telegram.calls().split_off(after);
    assert!(!format!("{text:?}").contains("You asked for"), "{text:?}");

    let after = write(&telegram, "/voice text");
    telegram.text(after, "are text now");
    let voices = sent(&telegram, "sendVoice");
    let after = say(&telegram);
    telegram.text(after, "You asked for three jars, spoken true");
    assert_eq!(sent(&telegram, "sendVoice"), voices);
    let printed = psyche.stop();
    assert!(!printed.contains("test-only"), "{printed}");
}

#[test]
fn words_in_a_voice_message_never_approve_an_action() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let (spoken, url) = service();
    let model = model(|request| {
        let words = last(request);
        if words.contains("write to jars.txt") {
            let arguments = json!({"path": "jars.txt", "content": "plums"}).to_string();
            return json!({"type": "function_call", "call_id": "a", "name": "write", "arguments": arguments});
        }
        says(if words.contains("allow it") {
            "heard later"
        } else {
            "finished"
        })
    });
    let psyche = start(root.path(), &telegram, &model, Some(&url));
    let file = root.path().join("work/jars.txt");
    let asks =
        |method: &str, call: &Value| method == "sendMessage" && call.get("reply_markup").is_some();

    // What was said asks for the action, and even that needs a button.
    *spoken.words.lock().unwrap() = "write to jars.txt, I approve it now".into();
    let (after, question) = telegram.call(say(&telegram), "question", asks);
    for words in ["yes, allow it", "/yes 1 1 1 1, allow it"] {
        *spoken.words.lock().unwrap() = words.into();
        let after = say(&telegram);
        telegram.text(after, "cannot approve or refuse");
        telegram.text(after, "Queued.");
        let after = write(&telegram, "/status");
        telegram.text(after, "waiting for your answer");
        assert!(!file.exists());
    }
    let calls = telegram.calls().split_off(after);
    assert!(!format!("{calls:?}").contains("<b>"), "{calls:?}");

    // The same question is still open for its buttons.
    telegram.press(OWNER, &private(), &buttons(&question)[0]);
    let (after, _) = telegram.text(after, "<b>Allowed</b>");
    telegram.text(after, "heard later");
    assert_eq!(fs::read_to_string(file).unwrap(), "plums");
    psyche.stop();
}

#[test]
fn without_a_working_service_recordings_and_text_go_on_as_before() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let (spoken, url) = service();
    let model = echo();

    // No service at all. The recording goes to the model, which cannot hear.
    let psyche = start(root.path(), &telegram, &model, None);
    telegram.text(say(&telegram), "fixture cannot read");
    let after = write(&telegram, "/voice");
    telegram.text(after, "No speech service is set up");
    let after = write(&telegram, "/voice audio");
    telegram.text(after, "answers come as text");
    let after = write(&telegram, "count the plums");
    telegram.text(after, "You asked for count the plums");
    psyche.stop();

    // A service that is down, for a chat that is still set to voice.
    spoken.mute.store(true, Ordering::SeqCst);
    let psyche = start(root.path(), &telegram, &model, Some(&url));
    let after = say(&telegram);
    telegram.text(after, "could not be written down");
    telegram.text(after, "fixture cannot read");
    let after = write(&telegram, "count the plums");
    let (after, _) = telegram.text(after, "You asked for count the plums");
    telegram.text(after, "could not be said aloud");

    // The gateway stops while the service is still at work.
    spoken.mute.store(false, Ordering::SeqCst);
    spoken.hangs.store(true, Ordering::SeqCst);
    let before = spoken.asked.lock().unwrap().len();
    let after = write(&telegram, "and again");
    let deadline = Instant::now() + LIMIT;
    while spoken.asked.lock().unwrap().len() == before {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    psyche.stop();
    telegram.text(after, "You asked for and again");
    assert_eq!(sent(&telegram, "sendVoice"), 0);
}

#[test]
fn a_lost_voice_receipt_does_not_send_the_answer_as_text() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let (_, url) = service();
    let psyche = start(root.path(), &telegram, &echo(), Some(&url));
    *telegram.shared.cut_next.lock().unwrap() = Some("sendVoice");
    let after = voice(&telegram, write(&telegram, "/voice count the plums"));
    write(&telegram, "/status");
    telegram.text(after, "Session:");
    psyche.stop();
    assert_eq!(sent(&telegram, "sendVoice"), 1);
    assert!(!telegram.all_text().contains("You asked for"));
    assert!(telegram.all_text().contains("could not confirm delivery"));
}
