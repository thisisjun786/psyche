// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Program contributions to a new session, in registration order.
use psyche_outlets::BoxFuture;
use psyche_outlets::outlets::{Cx, Instructing, Opening, OpeningIn, Plug, PlugError, Plugs};
use psyche_types::{Instructions, Note};

/// Append caller instructions and optional public folder guides after engine plugs.
/// Reserve the plug names `caller` and `folder` for these contributions. Supply
/// guides outermost first. Private notes belong in an engine's own opening plug.
pub fn assemble(mut engines: Plugs, caller: Instructions, guides: Vec<String>) -> Plugs {
    engines.instructing.push(Box::new(Caller(caller)));
    if !guides.is_empty() {
        engines.opening.push(Box::new(Folder(guides)));
    }
    engines
}

struct Caller(Instructions);

impl Plug<Instructing> for Caller {
    fn name(&self) -> &str {
        "caller"
    }

    fn at<'a>(
        &'a self,
        _: &'a OpeningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Instructions, PlugError>> {
        Box::pin(async { Ok(self.0.clone()) })
    }
}

struct Folder(Vec<String>);

// Recovery places new words only after retrying the outstanding request.
// Offer the folder update at that boundary, never on the retry itself.
pub(crate) struct RecoveredFolder(pub std::sync::Mutex<Option<String>>);

impl Plug<psyche_outlets::outlets::Heard> for RecoveredFolder {
    fn name(&self) -> &str {
        "folder"
    }

    fn at<'a>(
        &'a self,
        _: &'a psyche_outlets::outlets::HeardIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async {
            let mut pending = self
                .0
                .lock()
                .map_err(|_| PlugError("folder update".into()))?;
            Ok(pending
                .take()
                .map(crate::input::guide_note)
                .into_iter()
                .collect())
        })
    }
}

impl Plug<Opening> for Folder {
    fn name(&self) -> &str {
        "folder"
    }

    fn at<'a>(
        &'a self,
        _: &'a OpeningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async {
            Ok(self
                .0
                .iter()
                .cloned()
                .map(crate::input::guide_note)
                .collect())
        })
    }
}
