// SPDX-License-Identifier: AGPL-3.0-only
//! Shorter tool output for the model. Hand [`Folded`] to `Parts::outline`. A
//! log of a build or a test run that went well folds on this computer. With a
//! scorer, other long output keeps the lines that matter for the work, and a
//! long list of paths starts with the likely ones. A file is scored only if its
//! `read` said what it is about, and without scores it shows its ordinary page. The
//! journal keeps the whole text, and `look_back` reads it.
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
            match spotlight::fold(scorer, call, &text, &focus, &cancel).await {
                Some(gaps) => Shown::Without(gaps),
                None => spotlight::ordinary(&args, &text).map_or(Shown::Whole, Shown::Instead),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::RelevanceRequest;

    struct Scores(Option<f32>);
    impl Relevance for Scores {
        fn name(&self) -> &str {
            "fixed"
        }
        fn score<'a>(
            &'a self,
            request: &'a RelevanceRequest,
            _: &'a Cancel,
        ) -> BoxFuture<'a, Option<Vec<f32>>> {
            Box::pin(async { self.0.map(|score| vec![score; request.items.len()]) })
        }
    }

    #[tokio::test]
    async fn a_file_that_matters_as_a_whole_is_not_cut_to_a_page() {
        let text: Arc<str> = "abc\n".repeat(2500).into();
        let shown = async |score, local| {
            let printed = Printed {
                tool: "read".into(),
                args: r#"{"path":"a","about":"abc"}"#.into(),
                text: text.clone(),
                focus: Default::default(),
                local,
            };
            let outline = Folded(Some(Arc::new(Scores(score))));
            outline.outline(printed, Cancel::default()).await
        };
        assert_eq!(shown(Some(1.0), false).await, Shown::Without(vec![]));
        let page = "abc\n".repeat(2000) + "[next offset: 2001]";
        assert_eq!(shown(None, false).await, Shown::Instead(page.clone()));
        // Something was withdrawn, so nobody is asked.
        assert_eq!(shown(Some(1.0), true).await, Shown::Instead(page));
    }
}
