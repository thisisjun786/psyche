// SPDX-License-Identifier: AGPL-3.0-only
//! Shorter tool output for the model. Hand [`Folded`] to `Parts::outline`. A
//! log of a build or a test run that went well folds on this computer. With a
//! scorer, other long output keeps the lines that matter for the work, and a
//! long list of paths starts with the likely ones. The journal keeps the whole
//! text, and `look_back` reads it.
use psys_outlets::{BoxFuture, Relevance};
use psys_runtime::{Outline, Printed, Shown};
use psys_tools::spotlight;
use psys_types::Cancel;
use std::sync::Arc;

/// `None` folds only what needs no scorer.
#[derive(Clone, Default)]
pub struct Folded(pub Option<Arc<dyn Relevance>>);

impl Outline for Folded {
    fn outline(&self, printed: Printed, cancel: Cancel) -> BoxFuture<'_, Shown> {
        Box::pin(async move {
            let Printed {
                tool,
                args,
                text,
                focus,
                local,
            } = printed;
            // What was withdrawn may still stand in this text.
            let scorer = self.0.as_deref().filter(|_| !local);
            if tool == "find" {
                let Some(scorer) = scorer else {
                    return Shown::Whole;
                };
                let other = spotlight::order(scorer, &args, &text, &focus, &cancel).await;
                return other.map_or(Shown::Whole, Shown::Instead);
            }
            let call = (&*tool, &*args);
            Shown::Without(spotlight::fold(scorer, call, &text, &focus, &cancel).await)
        })
    }
}
