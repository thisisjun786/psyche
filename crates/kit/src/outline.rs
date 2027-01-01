// SPDX-License-Identifier: AGPL-3.0-only
//! Shorter tool output for the model. Hand [`Folded`] to `Parts::outline`. A
//! log of a build or a test run that went well folds on this computer. With a
//! scorer, other long output keeps the lines that matter for the work, and a
//! long list of paths starts with the likely ones. A file or web page is scored
//! only if its call said what it is about, and without scores it shows its
//! ordinary page. Lines that an earlier result still shows are named there and
//! not shown again. The
//! journal keeps the whole text, and `look_back` reads it.
use psys_outlets::{
    BoxFuture, Relevance,
    receipt::{Fold, Saving, Savings},
};
use psys_runtime::{Outline, Printed, Shown};
use psys_tools::{catalog, output, repeat::Seen, spotlight};
use psys_types::{
    Cancel,
    output::{VIEW, parts},
};
use std::{
    num::NonZeroU64,
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Clone, Default)]
pub struct Folded {
    scorer: Option<Arc<dyn Relevance>>,
    savings: Option<Savings>,
    /// Every result with this number is shown whole, and how many came so far.
    control: Option<(NonZeroU64, Arc<AtomicU64>)>,
}

impl Folded {
    /// `None` folds only what needs no scorer.
    #[must_use]
    pub fn new(scorer: Option<Arc<dyn Relevance>>) -> Self {
        Self {
            scorer,
            ..Self::default()
        }
    }

    /// Report what each shortened result spares.
    #[must_use]
    pub fn reporting(mut self, savings: Savings) -> Self {
        self.savings = Some(savings);
        self
    }

    /// Show every `each`-th result that would be shortened whole, and report it
    /// as such, so that a host can measure what shortening does to the work.
    /// A call that says what it looks for is never among them. It is off unless
    /// the host asks for it.
    #[must_use]
    pub fn control(mut self, each: Option<NonZeroU64>) -> Self {
        self.control = each.map(|each| (each, Arc::default()));
        self
    }

    /// Report the saving, and whether this one belongs to the control group.
    fn settle(&self, call: (&str, &str), before: &str, shown: Shown) -> Shown {
        let text = shown.instead.as_deref().unwrap_or(before);
        let repeats = shown.repeats.iter().map(|repeat| repeat.range.clone());
        let mut gaps: Vec<_> = shown.gaps.iter().cloned().chain(repeats).collect();
        gaps.sort_by_key(|gap| gap.start);
        if gaps.is_empty() {
            return shown;
        }
        let asked = catalog::purpose(call.1).is_some();
        let control = !asked
            && shown.instead.is_none()
            && self.control.as_ref().is_some_and(|(each, count)| {
                (count.fetch_add(1, Ordering::Relaxed) + 1).is_multiple_of(each.get())
            });
        if let Some(savings) = &self.savings {
            // What the model would have seen: an ordinary page, as far as it fits.
            let whole = spotlight::ordinary(call, text);
            let whole = whole.as_deref().unwrap_or(text);
            let whole = &whole[..whole.floor_char_boundary(VIEW)];
            let parts = parts(&(0..text.len()), &gaps);
            let count = |bytes: usize| u64::try_from(bytes).unwrap_or(u64::MAX);
            savings(Saving::Fold(Fold {
                tool: call.0.into(),
                before_bytes: count(whole.len()),
                before_tokens: count(output::tokens(whole)),
                after_bytes: count(parts.iter().map(Range::len).sum()),
                after_tokens: count(parts.iter().map(|p| output::tokens(&text[p.clone()])).sum()),
                repeated_bytes: count(shown.repeats.iter().map(|r| r.range.len()).sum()),
                control,
            }));
        }
        if control { Shown::default() } else { shown }
    }

    async fn shown(&self, printed: &Printed, cancel: &Cancel) -> Shown {
        let Printed {
            tool,
            args,
            text,
            focus,
            local,
            earlier,
        } = printed;
        // What was withdrawn may still stand in this text.
        let scorer = self.scorer.as_deref().filter(|_| !local);
        if tool == "find" {
            if let Some((list, gaps)) = spotlight::files(scorer, args, text, focus, cancel).await {
                return Shown {
                    gaps,
                    ..Shown::instead(list)
                };
            }
            let Some(scorer) = scorer else {
                return Shown::default();
            };
            let other = spotlight::order(scorer, args, text, focus, cancel).await;
            return other.map_or_else(Shown::default, Shown::instead);
        }
        let call = (&**tool, &**args);
        let seen: Vec<_> = (earlier.iter())
            .map(|result| Seen {
                seq: result.seq,
                text: &result.text,
                parts: &result.parts,
            })
            .collect();
        let repeats = spotlight::repeats(call, text, &seen);
        match spotlight::fold(scorer, call, text, &repeats, focus, cancel).await {
            Some(gaps) => Shown {
                gaps,
                repeats,
                ..Shown::default()
            },
            None => spotlight::ordinary(call, text).map_or_else(Shown::default, Shown::instead),
        }
    }
}

impl Outline for Folded {
    fn outline(&self, printed: Printed, cancel: Cancel) -> BoxFuture<'_, Shown> {
        Box::pin(async move {
            let shown = self.shown(&printed, &cancel).await;
            self.settle((&printed.tool, &printed.args), &printed.text, shown)
        })
    }

    fn telling(&self, log: &str) -> Vec<Range<usize>> {
        output::telling(log)
    }

    fn evidence(&self, call: (&str, &str), failed: bool, text: &str) -> Vec<Range<usize>> {
        spotlight::evidence(call, failed, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::RelevanceRequest;
    use psys_runtime::Earlier;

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
                earlier: vec![],
            };
            let outline = Folded::new(Some(Arc::new(Scores(score))));
            outline.outline(printed, Cancel::default()).await
        };
        assert_eq!(shown(Some(1.0), false).await, Shown::default());
        let page = "abc\n".repeat(2000) + "[next offset: 2001]";
        assert_eq!(shown(None, false).await, Shown::instead(page.clone()));
        // Something was withdrawn, so nobody is asked.
        assert_eq!(shown(Some(1.0), true).await, Shown::instead(page));
    }

    #[tokio::test]
    async fn every_saving_is_reported_and_a_control_group_sees_it_all() {
        use std::sync::Mutex;
        let log = "   Compiling a crate\n".repeat(400);
        let heard = Arc::new(Mutex::new(Vec::new()));
        let savings = heard.clone();
        let folded = Folded::new(None)
            .reporting(Arc::new(move |saving| {
                savings.lock().unwrap().push(saving);
            }))
            .control(NonZeroU64::new(3));
        let ask = async |tool: &str, args: &str, text: &str, earlier: Vec<Earlier>| {
            let printed = Printed {
                tool: tool.into(),
                args: args.into(),
                text: text.into(),
                focus: Default::default(),
                local: false,
                earlier,
            };
            folded.outline(printed, Cancel::default()).await
        };
        let build = r#"{"command":"cargo build"}"#;
        for n in 1..=6 {
            let shown = ask("shell", build, &log, vec![]).await;
            assert_eq!(shown == Shown::default(), n % 3 == 0, "{n}");
        }
        // Nothing to shorten is nothing to report or to compare.
        ask("shell", build, "done\n", vec![]).await;
        // A file that was just read is the same again.
        let file: String = (0..300).map(|n| format!("line {n}\n")).collect();
        let earlier = vec![Earlier {
            seq: 9,
            text: file.as_str().into(),
            parts: std::iter::once(0..file.len()).collect(),
        }];
        let shown = ask("read", r#"{"path":"a"}"#, &file, earlier).await;
        assert_eq!((shown.gaps.len(), shown.repeats.len()), (0, 1));
        let heard = heard.lock().unwrap();
        let folds: Vec<_> = heard
            .iter()
            .map(|saving| match saving {
                Saving::Fold(fold) => fold,
                other => panic!("{other:?}"),
            })
            .collect();
        let control: Vec<_> = folds.iter().map(|fold| fold.control).collect();
        assert_eq!(control, [false, false, true, false, false, true, false]);
        for fold in &folds {
            assert!(fold.after_bytes < fold.before_bytes / 5);
            assert!(fold.after_tokens < fold.before_tokens / 5);
        }
        assert_eq!(folds[0].before_bytes, log.len() as u64);
        assert_eq!(folds[0].repeated_bytes, 0);
        assert_eq!(
            folds[6].repeated_bytes,
            folds[6].before_bytes - folds[6].after_bytes
        );
    }
}
