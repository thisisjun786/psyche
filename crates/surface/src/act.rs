// SPDX-License-Identifier: AGPL-3.0-only
use crate::{Dialog, ElementId, Lost};
use serde::{Deserialize, Serialize};

/// Where to act.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Element(ElementId),
    /// From the top left corner of the view.
    Point {
        x: f64,
        y: f64,
    },
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    #[default]
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Modifier {
    Alt,
    Control,
    /// Command on a Mac.
    Meta,
    Shift,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "act", rename_all = "snake_case")]
pub enum Act {
    Navigate {
        address: String,
    },
    Back,
    Forward,
    Reload,
    Click {
        at: Target,
        #[serde(default)]
        button: Button,
        /// Two is a double click.
        #[serde(default = "once")]
        count: u32,
    },
    /// Enter text at the cursor, or in `into` after moving the cursor there.
    Type {
        text: String,
        #[serde(default)]
        into: Option<ElementId>,
        /// Put the text in place of what is there.
        #[serde(default)]
        replace: bool,
    },
    /// Press one key, such as `Enter`, `ArrowDown` or `a`.
    Press {
        key: String,
        #[serde(default)]
        with: Vec<Modifier>,
    },
    /// Move the page under `at`, or in the middle of the view.
    Scroll {
        #[serde(default)]
        at: Option<Target>,
        #[serde(default)]
        right: f64,
        #[serde(default)]
        down: f64,
    },
    /// Choose an option of a list by its label or its value.
    Choose {
        from: ElementId,
        option: String,
    },
    /// Answer the open dialog.
    Answer {
        accept: bool,
        #[serde(default)]
        text: Option<String>,
    },
}

const fn once() -> u32 {
    1
}

/// The screen took the input. What came of it is for the next look to tell.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Done {
    /// A dialog that stands open now.
    pub dialog: Option<Dialog>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Until {
    /// The page and what it asked for have arrived.
    Loaded,
    Text(String),
    NoText(String),
    /// The address contains this.
    Address(String),
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Error {
    /// `begun` tells whether part of the input had already left.
    #[error("the keyboard and pointer are no longer held: {why}")]
    Yielded { why: Lost, begun: bool },
    #[error("this element is no longer on the screen")]
    Gone,
    #[error("nothing of this element can be clicked")]
    Hidden,
    #[error("something else covers this element: {0}")]
    Covered(String),
    #[error("a dialog is open: {}", .0.message)]
    Dialog(Dialog),
    #[error("not supported here: {0}")]
    Unsupported(String),
    #[error("refused: {0}")]
    Refused(String),
    #[error("it did not happen in time")]
    Late,
    #[error("the screen is closed")]
    Closed,
    /// Look again before repeating it.
    #[error("the input was sent and no answer came: {0}")]
    Unknown(String),
}

impl Error {
    /// Whether the act may have reached the screen all the same. Look before
    /// repeating it.
    #[must_use]
    pub const fn may_have_acted(&self) -> bool {
        matches!(self, Self::Unknown(_) | Self::Yielded { begun: true, .. })
    }
}
