// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod act;
mod hands;
mod look;
mod sign_in;

pub use act::{Act, Button, Done, Error, Modifier, Target, Until};
pub use hands::{Busy, Hands, Lease, Lost};
pub use look::{Completeness, Dialog, Element, ElementId, Look, Missed, Picture, Shot, View, Want};
pub use sign_in::{Credential, CredentialSource, SignInForm};

use psys_outlets::BoxFuture;
use std::time::Duration;

/// One screen: a browser tab, a window or a desktop.
///
/// It reports what is there and does what it is told. It never calls a model
/// and never decides what to do next.
pub trait Surface: Send + Sync {
    /// Who holds the keyboard and pointer of this screen.
    fn hands(&self) -> &Hands;

    /// Read the screen. Nobody needs a lease to look.
    fn look<'a>(&'a self, want: &'a Want) -> BoxFuture<'a, Result<Look, Error>>;

    /// Do one thing. The lease is checked right before each input leaves, so
    /// nothing more is sent once the person has taken over.
    ///
    /// Dropping the future stops waiting for it. Input that has already left
    /// still arrives.
    fn act<'a>(&'a self, lease: &'a Lease, act: &'a Act) -> BoxFuture<'a, Result<Done, Error>>;

    /// Wait until something is true of the screen, for at most `limit`.
    fn wait<'a>(&'a self, until: &'a Until, limit: Duration) -> BoxFuture<'a, Result<(), Error>>;
}
