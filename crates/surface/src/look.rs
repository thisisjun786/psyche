// SPDX-License-Identifier: AGPL-3.0-only
use serde::{Deserialize, Serialize};

/// What to read. The default is every element and all the text, without
/// markup or a picture.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Want {
    /// Most elements to return. `None` returns all.
    pub elements: Option<usize>,
    /// Most characters of text to return. `None` returns all.
    pub text: Option<usize>,
    /// Also the markup, where a screen has any.
    pub markup: bool,
    pub picture: Option<Shot>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Shot {
    /// What is in view now.
    View,
    /// The whole page, including what has to be scrolled to.
    Whole,
}

/// One reading of a screen. The same screen gives the same reading.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Look {
    /// The full address, or an empty text where a screen has none.
    pub address: String,
    pub title: String,
    /// The tree of elements in reading order.
    pub elements: Vec<Element>,
    pub text: String,
    pub markup: Option<String>,
    /// Left out of the serialized look, where the bytes would be a list of numbers.
    #[serde(skip)]
    pub picture: Option<Picture>,
    pub view: Option<View>,
    /// A dialog that holds up everything else until it is answered.
    pub dialog: Option<Dialog>,
    pub completeness: Completeness,
}

/// Names one element for as long as its document is open. Pass it back as it
/// is. An element of a page that is gone is refused and never mistaken for one
/// of the next page.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct ElementId(pub String);

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Element {
    pub id: ElementId,
    /// Steps below the top of the tree.
    pub depth: usize,
    /// What it is to a person who uses assistive technology, such as `button`.
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    /// What else holds now, such as `disabled` or `checked=mixed`.
    pub states: Vec<String>,
}

/// An encoded picture and its type.
#[derive(Clone, Eq, PartialEq)]
pub struct Picture {
    pub mime: String,
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picture({}, {} bytes)", self.mime, self.bytes.len())
    }
}

/// Where the view stands on the page, in the units of [`Target::Point`](crate::Target::Point).
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct View {
    pub width: f64,
    pub height: f64,
    pub left: f64,
    pub top: f64,
    pub page_width: f64,
    pub page_height: f64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Dialog {
    /// Such as `alert`, `confirm`, `prompt` or `beforeunload`.
    pub kind: String,
    pub message: String,
}

/// How much of the screen this look could read. How long a capture ran is
/// another measure.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Completeness {
    /// Elements returned.
    pub read: usize,
    /// Elements found.
    pub found: usize,
    /// What is on the screen and not in this look. Parts that a page has not
    /// loaded yet are not on the screen and cannot be listed.
    pub missed: Vec<Missed>,
}

impl Completeness {
    #[must_use]
    pub fn whole(&self) -> bool {
        self.missed.is_empty()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Missed {
    /// The caller asked for fewer elements.
    Elements { left: usize },
    /// The caller asked for less text.
    Text { left: usize },
    /// A frame whose content the screen did not open to this look.
    Frame { address: String },
    /// Areas that are drawn. What they show is only in a picture.
    Drawn { areas: usize },
    /// Closed parts whose words are in the elements and not in the text.
    Closed { parts: usize },
    /// Rows of a list outside the view. Scroll there to read them.
    Scrolled { left: usize },
    /// A dialog holds up the page.
    Dialog,
    /// This browser or system cannot give this part.
    Unsupported { part: String },
}
