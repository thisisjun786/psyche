// SPDX-License-Identifier: AGPL-3.0-only
//! Pictures, documents and recordings that someone sends to the bot.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};

const PDF: &[u8] = b"%PDF-1.7 \x00\xff the lilac plan";

/// The smallest picture that a decoder accepts.
fn picture() -> Vec<u8> {
    STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==")
        .unwrap()
}

fn start(root: &Path, telegram: &Telegram, model: &str, name: &str) -> Psyche {
    let child = command(root, telegram, model)
        .env("PSYCHE_MODEL", name)
        .args(["--allow-user", &OWNER.to_string()])
        .spawn()
        .unwrap();
    Psyche { child }
}

/// Count the files of a request and repeat the last words.
fn reader() -> String {
    model(|request| {
        let input = request["input"].to_string();
        let count = |kind: &str| input.matches(&format!(r#""type":"{kind}""#)).count();
        let whole = input.contains(&STANDARD.encode(PDF));
        let (files, pictures) = (count("input_file"), count("input_image"));
        let words = ["Summarize it", "Compare them", "And again"];
        let asked = words.iter().rfind(|words| last(request).contains(**words));
        let asked = asked.copied().unwrap_or("nothing");
        says(&format!(
            "files {files}, pictures {pictures}, whole {whole}, asked {asked}"
        ))
    })
}

fn incoming(root: &Path) -> usize {
    let folder = root.join("home/telegram/incoming");
    fs::read_dir(folder).unwrap().count()
}

/// Files that the sessions keep.
fn kept(root: &Path) -> usize {
    let owners = fs::read_dir(root.join("home/sessions")).unwrap();
    owners
        .filter_map(|owner| fs::read_dir(owner.unwrap().path().join("files")).ok())
        .flatten()
        .filter(|file| !file.as_ref().unwrap().path().ends_with(".lock"))
        .count()
}

#[test]
fn a_document_and_an_album_reach_the_model_and_stay_with_the_session() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    {
        let mut files = telegram.shared.files.lock().unwrap();
        files.insert("plan".into(), PDF.into());
        files.insert("small".into(), b"no picture".to_vec());
        files.insert("large".into(), picture());
        let mut other = picture();
        other.push(0);
        files.insert("other".into(), other);
    }
    let model = reader();
    let psyche = start(root.path(), &telegram, &model, "gpt-6.2-sol");
    telegram.give(
        &private(),
        json!({"message_id": 1, "caption": "Summarize it",
            "document": {"file_id": "plan", "file_name": "../plan.pdf", "file_size": PDF.len()}}),
    );
    // What is written meanwhile keeps its place behind the file.
    let (after, _) = telegram.text(0, "files 1, pictures 0, whole true, asked Summarize it");
    assert_eq!(kept(root.path()), 1);

    // A group needs the name of the bot only once for an album.
    let group = json!({"chat": {"id": -80, "type": "supergroup"}});
    for (number, photo) in [("7", "large"), ("8", "other")] {
        let mut message = json!({"message_id": number.parse::<i64>().unwrap(), "media_group_id": "a",
            "photo": [{"file_id": "small", "file_size": 10}, {"file_id": photo, "file_size": 70}]});
        // The words can come with any of its pictures.
        if number == "8" {
            message["caption"] = "@plum_bot Compare them".into();
        }
        telegram.give(&group, message);
    }
    // Nobody named the bot for this one.
    telegram.give(
        &group,
        json!({"message_id": 9, "photo": [{"file_id": "small", "file_size": 10}]}),
    );
    let (after, call) = telegram.text(after, "pictures 2, whole false, asked Compare them");
    assert_eq!(call["chat_id"], -80);

    // The session holds the file, so a later turn still has it after a restart.
    psyche.stop();
    let psyche = start(root.path(), &telegram, &model, "gpt-6.2-sol");
    telegram.write(OWNER, &private(), "And again");
    telegram.text(after, "files 1, pictures 0, whole true, asked And again");
    assert_eq!(incoming(root.path()), 0);
    let printed = psyche.stop();
    assert!(!printed.contains("test-only"), "{printed}");
}

#[test]
fn a_file_that_cannot_come_is_named_and_nothing_is_sent() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    {
        let mut files = telegram.shared.files.lock().unwrap();
        files.insert("plan".into(), PDF.into());
        files.insert("noise".into(), vec![0xff, 0, 0x80, 3]);
        files.insert("voice".into(), b"OggS\0\x02 a voice".to_vec());
    }
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let model = model(move |request| {
        seen.lock().unwrap().push(last(request));
        says("PLAIN")
    });
    let psyche = start(root.path(), &telegram, &model, "fixture");
    let send = |kind: &str, file: Value| {
        let after = telegram.calls().len();
        let mut message = json!({"message_id": 3, "caption": "Summarize it"});
        message[kind] = file;
        telegram.give(&private(), message);
        after
    };
    let gone = json!({"file_id": "gone", "file_name": "gone.pdf"});
    telegram.text(send("document", gone), "gone.pdf did not arrive");
    let huge = json!({"file_id": "plan", "file_name": "huge.mov", "file_size": 46 << 20});
    let (_, call) = telegram.text(send("video", huge), "huge.mov did not arrive");
    assert!(call["text"].as_str().unwrap().contains("45 MiB"), "{call}");
    // This model reads neither of these, and says so before anything is kept.
    let plan = json!({"file_id": "plan", "file_name": "plan.pdf"});
    telegram.text(send("document", plan), "fixture cannot read");
    let voice = json!({"file_id": "voice", "mime_type": "audio/ogg"});
    telegram.text(send("voice", voice), "voice-3.ogg");
    let noise = json!({"file_id": "noise", "file_name": "noise.bin"});
    telegram.text(send("document", noise), "noise.bin");
    let after = send("sticker", json!({"file_id": "plan"}));
    telegram.text(after, "does not read stickers");
    assert!(asked.lock().unwrap().is_empty());
    assert_eq!((kept(root.path()), incoming(root.path())), (0, 0));

    // The conversation goes on.
    let after = telegram.calls().len();
    telegram.write(OWNER, &private(), "Hello");
    telegram.text(after, "PLAIN");
    let asked = asked.lock().unwrap().join("");
    assert!(!asked.contains("Summarize it"), "{asked}");
    psyche.stop();
}

#[test]
fn a_voice_message_reaches_a_model_that_hears_and_a_video_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let voice = b"OggS\0\x02 a voice".to_vec();
    let video = [b"\0\0\0\x18ftypmp42".as_slice(), &[0; 16]].concat();
    {
        let mut files = telegram.shared.files.lock().unwrap();
        files.insert("voice".into(), voice.clone());
        files.insert("video".into(), video);
    }
    let said = STANDARD.encode(&voice);
    let model = model(move |request| {
        let heard = request["input"].to_string().contains(&said);
        says(&format!("heard {heard}"))
    });
    let psyche = start(root.path(), &telegram, &model, "gpt-6.3-astra");
    telegram.give(
        &private(),
        json!({"message_id": 4, "voice": {"file_id": "voice", "file_size": voice.len()}}),
    );
    let (after, _) = telegram.text(0, "heard true");
    telegram.give(
        &private(),
        json!({"message_id": 5, "video": {"file_id": "video", "file_name": "walk.mp4"}}),
    );
    telegram.text(after, "walk.mp4");
    assert_eq!(kept(root.path()), 1);
    psyche.stop();
}
