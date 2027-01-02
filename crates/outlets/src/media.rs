// SPDX-License-Identifier: AGPL-3.0-only
//! What the files of a message are, which of them a model reads and what
//! stands in their place when it does not.
pub use psys_types::Attachment;
use psys_types::{Block, FileRef};
use std::sync::Arc;

/// Most bytes of originals that one request may carry. In Base64 they still
/// fit the 64 MiB body that a hub accepts.
pub const LIMIT: u64 = 45 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Image,
    Pdf,
    Audio,
    Video,
}

impl Kind {
    #[must_use]
    pub fn of(mime: &str) -> Option<Self> {
        match mime.split_once('/')? {
            ("image", _) => Some(Self::Image),
            ("application", "pdf") => Some(Self::Pdf),
            ("audio", _) => Some(Self::Audio),
            ("video", _) => Some(Self::Video),
            _ => None,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Pdf => "PDF",
            Self::Audio => "audio",
            Self::Video => "video",
        }
    }

    /// Where a person can turn with such a file.
    #[must_use]
    pub const fn readers(self) -> &'static str {
        match self {
            Self::Image => "Claude, GPT and Gemini models can read images.",
            Self::Pdf => {
                "Claude models with an Anthropic API key and GPT models with an OpenAI API key can read PDF files."
            }
            Self::Audio => {
                "gpt-6.3-astra with an OpenAI API key can read WAV, MP3, M4A and OGG. Gemini models with a Google API key can read WAV."
            }
            Self::Video => "No model that Psyche connects to can read video yet.",
        }
    }
}

/// What a model takes on the route that leads to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reads {
    /// Exact types. One that no document or test confirms stays out.
    pub types: &'static [&'static str],
    /// Most bytes of originals in one request.
    pub bytes: u64,
    /// Most bytes of a single picture.
    pub image: u64,
}

/// Why a file stays out, without what that means for whoever added it.
enum Misfit {
    Unreadable(String, &'static str),
    TooLarge(String),
    Full(String),
}

impl Reads {
    /// Text alone. Also the answer for a route nobody has confirmed.
    pub const NOTHING: Self = Self {
        types: &[],
        bytes: 0,
        image: 0,
    };

    #[must_use]
    pub const fn of(types: &'static [&'static str]) -> Self {
        Self {
            types,
            bytes: LIMIT,
            image: LIMIT,
        }
    }

    fn takes(&self, file: &FileRef) -> Result<(), Absent> {
        if !self.types.contains(&&*file.mime) {
            return Err(Absent::Unsupported);
        }
        if Kind::of(&file.mime) == Some(Kind::Image) && file.size > self.image {
            return Err(Absent::TooLarge);
        }
        Ok(())
    }

    /// Why new files cannot join a conversation. Files of earlier messages are no
    /// reason: [`admit`] lets the newest stay in a request. The text is for the
    /// person who added them.
    ///
    /// # Errors
    /// Names the file, the reason and what would read it.
    pub fn check(&self, model: &str, new: &[FileRef]) -> Result<(), String> {
        self.fit(model, new, 0).map_err(|misfit| match misfit {
            Misfit::Unreadable(why, readers) => format!("{why} Nothing was sent. {readers}"),
            Misfit::TooLarge(why) => format!("{why} Nothing was sent."),
            Misfit::Full(why) => {
                format!("{why} Nothing was sent. Send fewer or smaller files at once.")
            }
        })
    }

    /// The same for files that a tool returns to a conversation that already carries
    /// `held` bytes, which have to stay beside them. The text is for the model.
    ///
    /// # Errors
    /// Names the file, the reason and what would read it.
    pub fn check_returned(&self, model: &str, new: &[FileRef], held: u64) -> Result<(), String> {
        self.fit(model, new, held).map_err(|misfit| match misfit {
            Misfit::Unreadable(why, readers) => format!("{why} It was not attached. {readers}"),
            Misfit::TooLarge(why) | Misfit::Full(why) => format!("{why} It was not attached."),
        })
    }

    fn fit(&self, model: &str, new: &[FileRef], held: u64) -> Result<(), Misfit> {
        for file in new {
            let what = describe(file);
            match self.takes(file) {
                Ok(()) => {}
                Err(Absent::TooLarge) => {
                    return Err(Misfit::TooLarge(format!(
                        "{what}: {model} takes pictures of at most {} MiB.",
                        self.image >> 20
                    )));
                }
                Err(_) => {
                    let kind = Kind::of(&file.mime);
                    let why = format!(
                        "{what}: {model} cannot read {} on this connection.",
                        file.mime
                    );
                    return Err(Misfit::Unreadable(why, kind.map_or("", Kind::readers)));
                }
            }
        }
        let size = new
            .iter()
            .fold(held, |sum, file| sum.saturating_add(file.size));
        if size > self.bytes {
            let whose = if held == 0 {
                "These files"
            } else {
                "The files of this conversation"
            };
            return Err(Misfit::Full(format!(
                "{whose} would come to {} MiB, and a request to {model} holds {} MiB.",
                size.div_ceil(1 << 20),
                self.bytes >> 20
            )));
        }
        Ok(())
    }
}

/// `None` if the contents are no picture, document, recording or film that is
/// known here. The contents decide, never the name alone.
#[must_use]
pub fn attach(name: &str, bytes: impl Into<Arc<[u8]>>) -> Option<Attachment> {
    let bytes = bytes.into();
    let mime = identify(name, &bytes)?;
    Some(Attachment {
        name: clean(name),
        mime: mime.into(),
        bytes,
    })
}

/// Whether a file that starts with `head` is media and not text. Notes about
/// `ID3` tags can start like a recording, so a name that promises no media
/// needs contents that no text has.
#[must_use]
pub fn recognized(name: &str, head: &[u8]) -> bool {
    let text = || {
        !head.contains(&0)
            && std::str::from_utf8(head).map_or_else(|e| e.error_len().is_none(), |_| true)
    };
    identify(name, head).is_some() && (promised(name).is_some() || !text())
}

fn extension(name: &str) -> String {
    let end = name.rsplit_once('.').map_or("", |(_, end)| end);
    end.to_ascii_lowercase()
}

/// Whether a name promises a media file, so that other contents are a mistake
/// and not a text to read.
#[must_use]
pub fn promised(name: &str) -> Option<Kind> {
    Some(match &*extension(name) {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "heic" | "avif" | "tif" | "tiff" => {
            Kind::Image
        }
        "pdf" => Kind::Pdf,
        "wav" | "mp3" | "m4a" | "aac" | "flac" | "ogg" | "opus" => Kind::Audio,
        "mp4" | "m4v" | "mov" | "webm" | "mkv" | "avi" | "mpg" | "mpeg" => Kind::Video,
        _ => return None,
    })
}

/// Read the type from the first bytes. Only a container that holds either
/// sound or film asks the name.
fn identify(name: &str, bytes: &[u8]) -> Option<&'static str> {
    let sound = promised(name) == Some(Kind::Audio);
    let at = |start: usize, mark: &[u8]| bytes.get(start..start + mark.len()) == Some(mark);
    Some(if at(0, b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if at(0, b"\xff\xd8\xff") {
        "image/jpeg"
    } else if at(0, b"GIF87a") || at(0, b"GIF89a") {
        "image/gif"
    } else if at(0, b"RIFF") && at(8, b"WEBP") {
        "image/webp"
    } else if at(0, b"%PDF-") {
        "application/pdf"
    } else if at(0, b"RIFF") && at(8, b"WAVE") {
        "audio/wav"
    } else if at(0, b"fLaC") {
        "audio/flac"
    } else if at(0, b"OggS") {
        if sound { "audio/ogg" } else { "video/ogg" }
    } else if at(0, b"ID3") || sound && mpeg(bytes) {
        "audio/mpeg"
    } else if at(0, b"\x1a\x45\xdf\xa3") {
        if extension(name) == "mkv" {
            "video/x-matroska"
        } else {
            "video/webm"
        }
    } else if at(4, b"ftyp") {
        match bytes.get(8..12)? {
            b"heic" | b"heix" | b"mif1" => "image/heic",
            b"avif" => "image/avif",
            b"qt  " => "video/quicktime",
            brand if sound || brand.starts_with(b"M4A") => "audio/mp4",
            _ => "video/mp4",
        }
    } else {
        return None;
    })
}

/// The sync word of an MPEG layer III frame. Two bytes prove little, so the
/// caller also asks the name.
fn mpeg(bytes: &[u8]) -> bool {
    matches!(bytes, [0xff, second, ..] if second & 0xe6 == 0xe2)
}

/// A name becomes part of a line that the model reads, so it cannot start a
/// new one or close its bracket.
fn clean(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = name
        .chars()
        .map(|c| match c {
            '[' => '(',
            ']' => ')',
            c if c.is_control() || hidden(c) => ' ',
            c => c,
        })
        .take(120)
        .collect();
    let name = name.trim();
    if name.is_empty() {
        "file".into()
    } else {
        name.into()
    }
}

/// Marks that reorder or hide the text around them.
fn hidden(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

/// The name and kind of a file, as the model and a summary read them.
#[must_use]
pub fn describe(file: &FileRef) -> String {
    let kind = Kind::of(&file.mime).map_or("file", Kind::label);
    let name = if file.name.is_empty() {
        "file"
    } else {
        &file.name
    };
    format!("{name} · {kind}")
}

/// Fixed texts that take the place of a file. They depend on nothing but the
/// file and the reason, so that a repeated request keeps its bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Absent {
    Unsupported,
    TooLarge,
    Missing,
}

#[must_use]
pub fn placeholder(file: &FileRef, why: Absent) -> String {
    let why = match why {
        Absent::Unsupported => "unsupported by this model",
        Absent::TooLarge => "left out, over the size limit of this model",
        Absent::Missing => "original not available",
    };
    format!("[{} · {why}]", describe(file))
}

/// Tokens that a file costs, for a request no provider has metered. Its
/// Base64 length would count a photo as a book.
#[must_use]
pub fn estimate(file: &FileRef) -> u64 {
    /// A scanned page is larger and a page of text smaller.
    const PAGE: u64 = 64 << 10;
    match Kind::of(&file.mime) {
        Some(Kind::Image) => 1_600,
        // Providers read the text of a page and a picture of it, and take at
        // most a few hundred pages.
        Some(Kind::Pdf) => file.size.div_ceil(PAGE).clamp(1, 100) * 2_500,
        // 32 tokens for a second, at 16 KB.
        Some(Kind::Audio) => file.size.div_ceil(500).clamp(32, 300_000),
        Some(Kind::Video) => file.size.div_ceil(800).clamp(300, 500_000),
        None => file.size.div_ceil(4),
    }
}

/// Put text in place of each file that this model cannot take, and return the
/// places of the ones it gets. Under the limit the newest files stay. It stops
/// at the first that does not fit, so a later message moves none of them.
pub fn admit(messages: &mut [psys_types::ConversationItem], reads: Reads) -> Vec<(usize, usize)> {
    let mut room = reads.bytes;
    let mut full = false;
    let mut kept = Vec::new();
    for (at, message) in messages.iter_mut().enumerate().rev() {
        for (place, block) in message.blocks.iter_mut().enumerate().rev() {
            let Block::Media { file, .. } = block else {
                continue;
            };
            if let Err(why) = reads.takes(file) {
                *block = Block::Text(placeholder(file, why));
                continue;
            }
            full |= file.size > room;
            if full {
                *block = Block::Text(placeholder(file, Absent::TooLarge));
            } else {
                room -= file.size;
                kept.push((at, place));
            }
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::{collection::vec, prelude::*};
    use psys_types::{ConversationItem, Role};

    fn file(name: &str, mime: &str, size: u64) -> FileRef {
        FileRef {
            sha256: "0".repeat(64),
            size,
            mime: mime.into(),
            name: name.into(),
        }
    }

    #[test]
    fn the_contents_decide_what_a_file_is() {
        let read = |name: &str, bytes: &[u8]| attach(name, bytes).map(|a| a.mime);
        assert_eq!(
            read("a.txt", b"%PDF-1.7\n").as_deref(),
            Some("application/pdf")
        );
        assert_eq!(read("notes.pdf", b"plain words"), None);
        assert_eq!(read("notes.txt", "안녕".as_bytes()), None);
        assert_eq!(
            read("a.m4a", b"\0\0\0\x20ftypisom").as_deref(),
            Some("audio/mp4")
        );
        assert_eq!(
            read("a.mp4", b"\0\0\0\x20ftypisom").as_deref(),
            Some("video/mp4")
        );
        assert_eq!(
            read("a.wav", b"RIFF\0\0\0\0WAVEfmt ").as_deref(),
            Some("audio/wav")
        );
        // UTF-16 text starts with the same two bytes as some MPEG audio.
        assert_eq!(read("words.txt", b"\xff\xfeh\0i\0"), None);
        assert_eq!(
            read("a.mp3", b"\xff\xfb\x90\0").as_deref(),
            Some("audio/mpeg")
        );
    }

    #[test]
    fn a_text_that_starts_like_a_recording_is_still_a_text() {
        for (name, head) in [
            ("tags.txt", &b"ID3 tags name a song"[..]),
            ("LICENSE", b"GIF89a is a format"),
            ("notes.md", "%PDF- 로 시작".as_bytes()),
            // The head can end inside a character.
            ("notes.md", &"ID3 태그".as_bytes()[..6]),
            ("rose.png", b"version https://git-lfs.github.com/spec/v1"),
            ("main.rs", b"fn main() {}"),
        ] {
            assert!(!recognized(name, head), "{name}");
        }
        for (name, head) in [
            ("plan.pdf", &b"%PDF-1.7 plain"[..]),
            ("download", b"%PDF-1.7 \xff\xfe"),
            ("rose", b"\x89PNG\r\n\x1a\n"),
            ("voice.wav", b"RIFF\0\0\0\0WAVEfmt "),
        ] {
            assert!(recognized(name, head), "{name}");
        }
    }

    #[test]
    fn a_name_cannot_leave_its_line_or_bracket() {
        let named = attach("../x/a]\n[b.pdf", &b"%PDF-"[..]).unwrap();
        assert_eq!(named.name, "a) (b.pdf");
        let plain = attach("보고서 (최종).pdf", &b"%PDF-"[..]).unwrap();
        assert_eq!(plain.name, "보고서 (최종).pdf");
    }

    #[test]
    fn size_and_kind_set_the_cost_of_a_file() {
        assert_eq!(estimate(&file("a.png", "image/png", 5 << 20)), 1_600);
        assert!(estimate(&file("a.pdf", "application/pdf", 45 << 20)) <= 250_000);
        assert!(estimate(&file("a.wav", "audio/wav", 1 << 20)) < 3_000);
    }

    #[test]
    fn a_refusal_names_the_file_the_reason_and_who_can_read_it() {
        let reads = Reads {
            image: 7 << 20,
            ..Reads::of(&["image/png", "application/pdf"])
        };
        let check = |file| reads.check("claude-x", &[file]);
        let full = file("a.pdf", "application/pdf", 45 << 20);
        assert_eq!(check(full.clone()), Ok(()));
        let more = [full, file("b.pdf", "application/pdf", 1)];
        let why = reads.check("claude-x", &more).unwrap_err();
        assert!(why.contains("46 MiB") && why.contains("45 MiB"), "{why}");
        let why = check(file("a.wav", "audio/wav", 1)).unwrap_err();
        assert!(
            why.contains("a.wav · audio") && why.contains("Gemini"),
            "{why}"
        );
        let why = check(file("a.png", "image/png", 8 << 20)).unwrap_err();
        assert!(why.contains("at most 7 MiB"), "{why}");
    }

    #[test]
    fn the_newest_files_stay_and_the_rest_become_text() {
        let pdf = |name: &str, size| Block::Media {
            file: file(name, "application/pdf", size),
            data: None,
        };
        let say = |blocks| ConversationItem {
            role: Role::User,
            blocks,
        };
        let reads = Reads {
            bytes: 10,
            ..Reads::of(&["application/pdf"])
        };
        let mut all = vec![
            say(vec![pdf("small.pdf", 1)]),
            say(vec![pdf("large.pdf", 9)]),
            say(vec![
                Block::Media {
                    file: file("talk.mp4", "video/mp4", 1),
                    data: None,
                },
                pdf("new.pdf", 4),
            ]),
        ];
        assert_eq!(admit(&mut all, reads), [(2, 1)]);
        let text = |at: usize, place: usize| match &all[at].blocks[place] {
            Block::Text(text) => text.as_str(),
            _ => "",
        };
        // The small one would fit, but it would leave again with the next file.
        assert!(text(0, 0).contains("over the size limit"));
        assert!(text(1, 0).contains("over the size limit"));
        assert_eq!(text(2, 0), "[talk.mp4 · video · unsupported by this model]");
        // Another message that fits leaves every earlier choice as it was.
        let before = all.clone();
        all.push(say(vec![pdf("next.pdf", 6)]));
        assert_eq!(admit(&mut all, reads), [(3, 0), (2, 1)]);
        assert_eq!(all[..3], before);
    }

    proptest! {
        /// Against the plain rule: from the newest on, take files that the model
        /// reads until one does not fit.
        #[test]
        fn a_request_never_exceeds_its_limit_and_a_later_message_moves_no_file(
            sizes in vec((0..=LIMIT + 1, 0..5u8), 0..12),
            split in 1..4usize,
        ) {
            let reads = Reads { image: 7 << 20, ..Reads::of(&["image/png", "application/pdf"]) };
            let files: Vec<_> = sizes
                .iter()
                .map(|&(size, kind)| match kind {
                    0 => file("a", "video/mp4", size),
                    1 => file("a", "image/png", size),
                    2 => file("a", "application/pdf", size),
                    // Several of these fit, and some come to exactly the limit.
                    3 => file("a", "application/pdf", LIMIT / 3),
                    _ => file("a", "image/png", size % (8 << 20)),
                })
                .collect();
            let media = |file: &FileRef| Block::Media { file: file.clone(), data: None };
            let say = |files: &[FileRef]| ConversationItem {
                role: Role::User,
                blocks: files.iter().map(media).collect(),
            };
            let mut all: Vec<_> = files.chunks(split).map(say).collect();
            let at = |(message, place): (usize, usize)| message * split + place;
            let kept: Vec<_> = admit(&mut all, reads).into_iter().map(at).collect();

            let readable = |file: &FileRef| {
                file.mime != "video/mp4" && (file.mime != "image/png" || file.size <= reads.image)
            };
            let mut room = LIMIT;
            let newest = files.iter().enumerate().rev().filter(|(_, file)| readable(file));
            let plain: Vec<_> = newest
                .map_while(|(at, file)| {
                    room = room.checked_sub(file.size)?;
                    Some(at)
                })
                .collect();
            prop_assert_eq!(&kept, &plain);
            for (at, block) in all.iter().flat_map(|message| &message.blocks).enumerate() {
                prop_assert_eq!(matches!(block, Block::Media { .. }), kept.contains(&at));
            }

            // What the person may add always stays, whatever came before it. What a
            // tool may add is exactly what stays beside the files before it.
            if let Some((new, held)) = files.split_last() {
                let new = std::slice::from_ref(new);
                prop_assert_eq!(reads.check("m", new).is_ok(), kept.contains(&held.len()));
                let size: u64 = files[..held.len()]
                    .iter()
                    .enumerate()
                    .filter(|(at, _)| kept.contains(at))
                    .map(|(_, file)| file.size)
                    .sum();
                let fits = reads.check_returned("m", new, size).is_ok();
                prop_assert_eq!(fits, kept.contains(&held.len()));
            }
            // A second pass over the same request changes nothing.
            let before = all.clone();
            prop_assert_eq!(admit(&mut all, reads).len(), kept.len());
            prop_assert_eq!(all, before);
        }
    }
}
