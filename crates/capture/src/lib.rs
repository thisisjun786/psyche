// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

use psys_outlets::BoxFuture;
use psys_types::{At, FileRef, Json};

mod recorder;
mod span;
pub use recorder::{Recorder, Round};
pub use span::{Span, covered, missed};

/// What a device noticed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// An app or a window was in front, for the whole span.
    Window,
    /// The words on a screen, from the app itself or from OCR.
    Screen,
    /// Speech or another sound, with its transcript as the text.
    Sound,
    /// Something the person shared or saved on purpose.
    Share,
}

impl Kind {
    pub const ALL: [Self; 4] = [Self::Window, Self::Screen, Self::Sound, Self::Share];

    /// The name that a store keeps.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Screen => "screen",
            Self::Sound => "sound",
            Self::Share => "share",
        }
    }

    #[must_use]
    pub fn of(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// One thing that was captured, kept as the device reported it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Original {
    /// Chosen by the device and never used again for this person, such as a UUID.
    /// Sending the same original twice keeps one.
    pub id: String,
    pub device: String,
    pub kind: Kind,
    /// Both ends are the same for a single moment.
    pub span: Span,
    /// The app, by the name its system gives it.
    pub app: Option<String>,
    /// The title of the window.
    pub title: Option<String>,
    /// The full address of the page.
    pub address: Option<String>,
    /// The words on the screen, the transcript or what was shared.
    pub text: String,
    /// Whatever else the device knows, such as who spoke.
    pub detail: Option<Json>,
    /// Screenshots and recordings. The large-file store has their bytes.
    pub files: Vec<FileRef>,
}

/// A device was capturing this kind of thing for the whole span.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coverage {
    pub device: String,
    pub kind: Kind,
    pub span: Span,
}

/// What a device hands over at once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    pub originals: Vec<Original>,
    /// Longer spans with the same start replace shorter ones, so a device can
    /// report again while it goes on.
    pub coverage: Vec<Coverage>,
    /// How far the recorder has read now.
    pub cursor: Option<Moved>,
}

/// The place up to which the recorder of a device has read, in its own words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    pub device: String,
    /// The one it read from.
    pub from: Option<String>,
    pub to: Option<String>,
}

/// Which originals to read. Every part that is set has to match.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    /// Found as written, in any case, in the text, the title or the address.
    pub words: Option<String>,
    pub device: Option<String>,
    pub kind: Option<Kind>,
    pub app: Option<String>,
    /// A site or any address on it.
    pub site: Option<String>,
    /// Originals of which at least a part lies in this span.
    pub span: Option<Span>,
    /// Go on after this one, the last original of the page before.
    pub after: Option<(At, String)>,
}

/// An original and its place in the order of arrival.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arrival {
    pub number: u64,
    pub original: Original,
}

/// Which originals to delete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delete {
    Ids(Vec<String>),
    /// Every original of which at least a part lies in this span.
    Span(Span),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The same call fails again.
    #[error("invalid capture: {0}")]
    Invalid(&'static str),
    /// The store has another original under this ID. It keeps that one and
    /// nothing of the batch.
    #[error("another original already has the ID {0}")]
    Changed(String),
    /// Another round for this device was faster. Nothing of this one was kept.
    #[error("another round moved this device on")]
    Moved,
    #[error(transparent)]
    Recorder(#[from] psys_connector_runner::Error),
    /// The store did not answer. Sending the same batch again is safe.
    #[error("the capture store did not answer: {0}")]
    Unsure(String),
}

/// The originals of one person. Nothing in it expires, and no call reaches the
/// originals of anyone else.
pub trait Store: Send + Sync {
    /// Keep all of a batch or nothing. Returns how many originals are new.
    fn put<'a>(&'a self, batch: &'a Batch) -> BoxFuture<'a, Result<u64, Error>>;
    /// How far the recorder of this device has read.
    fn cursor<'a>(&'a self, device: &'a str) -> BoxFuture<'a, Result<Option<String>, Error>>;
    fn get<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<Original>, Error>>;
    /// At most `limit` originals, the latest start first.
    fn find<'a>(
        &'a self,
        query: &'a Query,
        limit: u32,
    ) -> BoxFuture<'a, Result<Vec<Original>, Error>>;
    /// The originals that arrived after this number, oldest first. Empty at the end.
    fn arrived(&self, after: u64, limit: u32) -> BoxFuture<'_, Result<Vec<Arrival>, Error>>;
    /// The parts of the span in which the device was capturing. [`missed`] turns
    /// them into the parts in which it was not.
    fn covered<'a>(&'a self, asked: &'a Coverage) -> BoxFuture<'a, Result<Vec<Span>, Error>>;
    /// Returns how many originals are gone. The coverage stays, because the device
    /// did capture then. So do the files, which something else can name as well.
    fn delete<'a>(&'a self, which: &'a Delete) -> BoxFuture<'a, Result<u64, Error>>;
}

/// The host that an address belongs to, in lower case and without `www.`. An
/// address can lack its scheme, as browsers show it.
#[must_use]
pub fn site(address: &str) -> Option<String> {
    let address = address.trim();
    let host = |text: &str| {
        let url = url::Url::parse(text).ok()?;
        let host = url.host_str()?.to_lowercase();
        let host = host.strip_prefix("www.").unwrap_or(&host);
        // No name of a host is longer.
        (!host.is_empty() && host.len() <= 253).then(|| host.to_owned())
    };
    if address.contains("://") {
        return host(address);
    }
    let front = address.split(['/', '?', '#']).next()?;
    let bare = front.contains('.') && !front.contains(['@', '\\']);
    bare.then(|| host(&format!("https://{address}"))).flatten()
}

// PostgreSQL and the calendar both reach further. A device that reports a later
// time has sent the wrong unit.
const LAST: At = At(253_402_300_799_999);
/// Index entries of PostgreSQL hold no longer names.
const NAME: usize = 1024;

fn name(text: &str) -> Result<(), Error> {
    if text.trim().is_empty() || text.len() > NAME {
        return Err(Error::Invalid(
            "an ID, a device and an app need a name of at most 1,024 bytes",
        ));
    }
    words(text)
}

fn words(text: &str) -> Result<(), Error> {
    if text.contains('\0') {
        return Err(Error::Invalid("text holds no zero character"));
    }
    Ok(())
}

impl Span {
    /// # Errors
    /// The end is before the start or later than the year 9999.
    pub fn check(self) -> Result<(), Error> {
        if self.from > self.until || self.until > LAST {
            return Err(Error::Invalid(
                "a span ends after it starts, by the year 9999",
            ));
        }
        Ok(())
    }
}

impl Coverage {
    /// # Errors
    /// No store could keep it.
    pub fn check(&self) -> Result<(), Error> {
        name(&self.device)?;
        self.span.check()
    }
}

impl Original {
    /// # Errors
    /// No store could keep it.
    pub fn check(&self) -> Result<(), Error> {
        name(&self.id)?;
        name(&self.device)?;
        self.app.as_deref().map_or(Ok(()), name)?;
        self.span.check()?;
        let detail = self.detail.as_ref().map(|json| json.0.as_str());
        for text in [self.title.as_deref(), self.address.as_deref(), detail]
            .into_iter()
            .flatten()
            .chain([self.text.as_str()])
        {
            words(text)?;
        }
        for file in &self.files {
            words(&file.mime)?;
            words(&file.name)?;
            let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
            if file.sha256.len() != 64 || !file.sha256.bytes().all(hex) {
                return Err(Error::Invalid("a file goes by its lowercase SHA-256"));
            }
        }
        Ok(())
    }
}

impl Batch {
    /// # Errors
    /// The first part that no store could keep.
    pub fn check(&self) -> Result<(), Error> {
        self.originals.iter().try_for_each(Original::check)?;
        self.coverage.iter().try_for_each(Coverage::check)?;
        let Some(cursor) = &self.cursor else {
            return Ok(());
        };
        name(&cursor.device)?;
        cursor.to.as_deref().map_or(Ok(()), words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_is_the_same_however_the_browser_shows_the_address() {
        for address in [
            "https://www.Example.com/inbox?q=1#top",
            "http://example.com:8080",
            "example.com:8080/inbox",
            "www.example.com?q=a@b",
            " example.com ",
        ] {
            assert_eq!(site(address).as_deref(), Some("example.com"), "{address}");
        }
        assert_eq!(
            site("https://mail.example.com/").as_deref(),
            Some("mail.example.com")
        );
        assert_eq!(site("https://한글.kr/").as_deref(), Some("xn--bj0bj06e.kr"));
        for address in [
            "",
            "about:blank",
            "file:///tmp/note.txt",
            "mailto:mara@example.com",
            r"C:\notes.txt",
            "New tab",
        ] {
            assert_eq!(site(address), None, "{address}");
        }
    }

    #[test]
    fn ordinary_originals_pass_and_only_what_cannot_be_stored_is_refused() {
        let original = Original {
            id: "1".into(),
            device: "mac".into(),
            kind: Kind::Screen,
            span: Span::at(At(1)),
            app: Some("com.apple.Safari".into()),
            title: Some(String::new()),
            address: Some("https://bank.example/?token=abc".into()),
            text: "password: hunter2\n\u{1F680}".into(),
            detail: Some(Json(r#"{"language":"ko"}"#.into())),
            files: vec![],
        };
        assert_eq!(original.check(), Ok(()));
        let broken: [fn(&mut Original); 6] = [
            |o| o.id.clear(),
            |o| o.device = "x".repeat(1025),
            |o| o.text.push('\0'),
            |o| o.span.until = At(0),
            |o| o.span = Span::at(At(1_767_225_600_000_000)),
            |o| {
                o.files.push(FileRef {
                    sha256: "AB".repeat(32),
                    size: 1,
                    mime: "image/png".into(),
                    name: "a".into(),
                });
            },
        ];
        for (i, change) in broken.into_iter().enumerate() {
            let mut bad = original.clone();
            change(&mut bad);
            assert!(matches!(bad.check(), Err(Error::Invalid(_))), "{i}");
        }
        for kind in Kind::ALL {
            assert_eq!(Kind::of(kind.name()), Some(kind));
        }
    }
}
