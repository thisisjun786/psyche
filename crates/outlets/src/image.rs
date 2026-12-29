// SPDX-License-Identifier: AGPL-3.0-only
//! Make and change pictures. An image request can cost money without an answer
//! arriving, so a [`Jobs`] store remembers it before it is sent.
mod pixels;
mod size;

use crate::{BoxFuture, Cancel, budget::Deferred, capability::Refusal};
pub(crate) use pixels::Pixels;
pub use pixels::{Mask, Polarity};
pub use size::size;
use std::fmt;

/// The most bytes one input or output picture may have.
pub const MAX_BYTES: usize = 32 << 20;
/// The most pixels an input picture may have.
pub const MAX_PIXELS: u64 = 1 << 26;

/// A picture file. Its kind and size come from its own bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct Picture {
    bytes: Vec<u8>,
    size: (u32, u32),
}

impl Picture {
    /// # Errors
    /// Fails if this is not a PNG, JPEG or WebP file of a usable size.
    pub fn new(bytes: Vec<u8>) -> Result<Self, ImageError> {
        let size = size(&bytes)
            .filter(|_| size::whole(&bytes))
            .ok_or(ImageError::Invalid("A picture cannot be read"))?;
        if bytes.len() > MAX_BYTES || u64::from(size.0) * u64::from(size.1) > MAX_PIXELS {
            return Err(ImageError::Invalid("A picture is too large"));
        }
        Ok(Self { bytes, size })
    }

    /// A PNG file with the color that `paint` gives for each position.
    #[must_use]
    pub fn paint(width: u32, height: u32, paint: impl Fn(u32, u32) -> [u8; 3]) -> Option<Self> {
        Self::new(pixels::paint(width, height, paint)?).ok()
    }

    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[must_use]
    pub fn mime(&self) -> &'static str {
        match self.bytes.first() {
            Some(0x89) => "image/png",
            Some(0xff) => "image/jpeg",
            _ => "image/webp",
        }
    }

    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        self.size
    }
}

impl fmt::Debug for Picture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (width, height) = self.size;
        write!(f, "Picture({} {width}x{height})", self.mime())
    }
}

/// The size of the result.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Frame {
    /// Whatever the model returns.
    #[default]
    Auto,
    Size {
        width: u32,
        height: u32,
    },
    Aspect {
        width: u32,
        height: u32,
    },
}

/// One request. A gateway refuses any part that its provider cannot take, and
/// never drops one silently.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ImageRequest {
    pub prompt: String,
    /// The picture to change. Without one the model makes a new picture.
    pub base: Option<Picture>,
    /// Which part of `base` may change.
    pub mask: Option<Mask>,
    /// Pictures to take a subject, style or color from, in the order that the
    /// prompt names them. They come after `base`.
    pub references: Vec<Picture>,
    pub frame: Frame,
    pub quality: Option<String>,
    pub count: usize,
}

impl ImageRequest {
    #[must_use]
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            base: None,
            mask: None,
            references: Vec::new(),
            frame: Frame::Auto,
            quality: None,
            count: 1,
        }
    }

    /// Whether these pictures have the number and size that was asked for.
    #[must_use]
    pub fn fits(&self, pictures: &[Picture]) -> bool {
        let sized = |picture: &Picture| {
            let (wide, high) = picture.size();
            match self.frame {
                Frame::Auto => true,
                Frame::Size { width, height } => (wide, high) == (width, height),
                Frame::Aspect { width, height } => same_ratio((wide, high), (width, height)),
            }
        };
        pictures.len() == self.count && pictures.iter().all(sized)
    }

    /// # Errors
    /// Fails if the parts do not fit together.
    pub fn check(&self) -> Result<(), ImageError> {
        let invalid = |why| Err(ImageError::Invalid(why));
        if self.prompt.trim().is_empty() {
            return invalid("An image request needs a prompt");
        }
        if !(1..=16).contains(&self.count) {
            return invalid("An image request asks for one to sixteen pictures");
        }
        if let Frame::Size { width, height } | Frame::Aspect { width, height } = self.frame
            && (width == 0 || height == 0)
        {
            return invalid("The requested size is empty");
        }
        match (&self.mask, &self.base) {
            (Some(_), None) => invalid("A mask needs the picture that it belongs to"),
            (Some(mask), Some(base)) if mask.size() != base.size() => {
                invalid("A mask needs the same size as its picture")
            }
            _ => Ok(()),
        }
    }
}

/// Models round sizes, so a ratio is right within two percent.
pub(crate) fn same_ratio(actual: (u32, u32), wanted: (u32, u32)) -> bool {
    let ratio = |(width, height): (u32, u32)| f64::from(width) / f64::from(height);
    (ratio(actual) / ratio(wanted) - 1.0).abs() < 0.02
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ImageResult {
    /// The request stays open under this name. Store the pictures, then pass
    /// it to [`Images::close`].
    pub ticket: Ticket,
    pub pictures: Vec<Picture>,
    /// The quality the provider says it applied.
    pub quality: Option<String>,
    /// Whether the number and size of the pictures are what was asked for.
    /// They were paid for either way. Unknown for a resumed request, because
    /// the store never holds what was asked.
    pub exact: Option<bool>,
}

/// Names one image request in a [`Jobs`] store.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Ticket(pub String);

/// Work that a provider has accepted and will finish later.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Job {
    pub id: String,
    /// The address that reports its progress.
    pub poll: String,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct OpenJob {
    pub ticket: Ticket,
    /// What [`Jobs::begin`] was given.
    pub request: String,
    /// Absent if no answer to the request arrived. Nobody can ask the provider
    /// about such a request.
    pub job: Option<Job>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum JobError {
    /// The same request is already open.
    Open(Ticket),
    Unknown,
    /// The store could not be read or written.
    Storage,
}

/// Remembers image requests across a crash. Every method returns only after
/// its change is durable.
pub trait Jobs: Send + Sync {
    /// Called before a request is sent. `request` identifies its content and
    /// route. It fails while an equal request is open, so that a repeat after
    /// a lost answer cannot buy the same picture twice.
    fn begin(&self, request: &str) -> Result<Ticket, JobError>;
    /// Called before the first question about the job.
    fn accepted(&self, ticket: &Ticket, job: &Job) -> Result<(), JobError>;
    /// Called once nothing more is expected from the request.
    fn settle(&self, ticket: &Ticket) -> Result<(), JobError>;
    /// The requests without a known result, the oldest first.
    fn open(&self) -> Result<Vec<OpenJob>, JobError>;
}

/// Why there is no picture. Only [`ImageError::Uncertain`] can still cost money.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ImageError {
    /// The request contradicts itself. Nothing was sent.
    Invalid(&'static str),
    /// This provider cannot do what was asked. Nothing was sent.
    Unsupported(&'static str),
    /// No probe has verified an option. Nothing was sent.
    Unproven(Refusal),
    /// The budget is closed. Nothing was sent.
    Deferred(Deferred),
    /// The request contains a protected value. Nothing was sent.
    Protected,
    /// The same request is open. Resume it, or close it to give up on it.
    Open(Ticket),
    /// The store of open requests failed. Nothing was sent.
    Storage,
    /// Cancelled before anything was sent.
    Cancelled,
    /// The provider did not take the request. It may be sent again later.
    Later { after_ms: Option<u64> },
    /// The provider refused the account.
    Access,
    /// The provider refused the request and would do so again.
    Rejected,
    /// The provider's content rules stopped the request or its result.
    Moderated,
    /// The provider reported that its work failed.
    Failed,
    /// The provider may have done the work. Do not send the request again.
    Uncertain(Ticket),
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Invalid(why) | Self::Unsupported(why) => why,
            Self::Unproven(refusal) => return refusal.fmt(f),
            Self::Deferred(_) => "The budget is closed",
            Self::Protected => "The image request contains a protected value",
            Self::Open(_) => "The same image request is still open",
            Self::Storage => "The store of open image requests is unavailable",
            Self::Cancelled => "The image request was cancelled",
            Self::Later { .. } => "The image provider is not available",
            Self::Access => "The image provider refused the account",
            Self::Rejected => "The image provider refused the request",
            Self::Moderated => "The image provider's content rules stopped the request",
            Self::Failed => "The image provider could not finish the request",
            Self::Uncertain(_) => "It is unknown whether the image provider did the work",
        })
    }
}
impl std::error::Error for ImageError {}

/// Makes and changes pictures. The host chooses the model.
pub trait Images: Send + Sync {
    /// Send one request. It stays open until [`Images::close`], also if the
    /// future is dropped or cancelled. Only a known failure closes it by
    /// itself.
    fn create<'a>(
        &'a self,
        request: &'a ImageRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<ImageResult, ImageError>>;

    /// Fetch the result of an open request without sending it again.
    fn resume<'a>(
        &'a self,
        ticket: &'a Ticket,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<ImageResult, ImageError>>;

    /// End a request after its pictures are stored, or give up on it. An
    /// equal request can be bought after this.
    ///
    /// # Errors
    /// Fails if the request is unknown or the store failed. It then stays open.
    fn close(&self, ticket: &Ticket) -> Result<(), ImageError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mask_belongs_to_a_picture_of_its_size() {
        let base = Picture::paint(4, 2, |_, _| [0, 0, 255]).unwrap();
        assert_eq!((base.size(), base.mime()), ((4, 2), "image/png"));
        let mut request = ImageRequest::new("Paint it red.");
        assert_eq!(request.check(), Ok(()));
        request.mask = Mask::new(4, 2, |x, _| x > 1);
        assert!(request.check().is_err());
        request.base = Some(base);
        assert_eq!(request.check(), Ok(()));
        request.mask = Mask::new(2, 4, |_, _| true);
        assert!(request.check().is_err());
        request.mask = None;
        request.count = 0;
        assert!(request.check().is_err());
        assert!(Picture::new(b"not a picture".to_vec()).is_err());
    }
}
