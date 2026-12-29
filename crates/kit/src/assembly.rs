// SPDX-License-Identifier: AGPL-3.0-only
//! Program contributions to a new session, in registration order.
use psyche_outlets::BoxFuture;
use psyche_outlets::outlets::{
    Cx, Heard, HeardIn, Instructing, Opening, OpeningIn, Plug, PlugError, Plugs,
};
use psyche_types::{Instructions, Note, Seen, SessionKey};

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

/// Folder guides have no revisioned source in the store. Keep their snapshot
/// local and use the same visibility for opening text and later changes.
pub fn guide_note(text: String) -> Note {
    Note {
        text,
        from: Vec::new(),
        seen: Seen::Everyone,
    }
}

/// Offer a plug's notes to one conversation only. Delegated tasks share the
/// product's plugs and owner, and a world's news is not meant for them.
pub struct Within<P> {
    pub key: SessionKey,
    pub plug: P,
}

impl<P: Plug<Heard>> Plug<Heard> for Within<P> {
    fn name(&self) -> &str {
        self.plug.name()
    }

    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        if input.session != self.key.name || input.owner != self.key.owner {
            return Box::pin(async { Ok(Vec::new()) });
        }
        self.plug.at(input, cx)
    }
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
pub struct RecoveredFolder(pub std::sync::Mutex<Option<String>>);

impl Plug<Heard> for RecoveredFolder {
    fn name(&self) -> &str {
        "folder"
    }

    fn at<'a>(&'a self, _: &'a HeardIn, _: &'a Cx) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async {
            let mut pending = self
                .0
                .lock()
                .map_err(|_| PlugError("folder update".into()))?;
            Ok(pending.take().map(guide_note).into_iter().collect())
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
        Box::pin(async { Ok(self.0.iter().cloned().map(guide_note).collect()) })
    }
}
