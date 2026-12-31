// SPDX-License-Identifier: AGPL-3.0-only
//! Mark which parts of a long text matter for the work at hand. This is an
//! accessory. Its scores are advice, and work goes on in the same way without
//! them.
use crate::{BoxFuture, Cancel};

/// What the reader is doing. Leave out anything the scorer may not see.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Focus {
    pub task: String,
    /// The latest commands or calls, the oldest first.
    pub commands: Vec<String>,
    /// The latest words of the reader.
    pub said: String,
    /// Why the reader opened this text.
    pub intent: String,
}

/// Items of one source and the question to score them by.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelevanceRequest {
    pub focus: Focus,
    /// Where the items come from, such as a command or a file name.
    pub source: String,
    /// Lines or passages, in their own order.
    pub items: Vec<String>,
    /// What makes an item relevant.
    pub probe: String,
}

/// Scores items. The host chooses the model.
pub trait Relevance: Send + Sync {
    fn name(&self) -> &str;

    /// One score from zero to one per item, in the order of the items. Scores
    /// only compare items of the same request.
    ///
    /// `None` means that nothing was learned: the scorer is off, resting, down
    /// or was cancelled. Then keep every item and go on. An implementation
    /// never reports an outage, because nothing may stop for lack of advice.
    fn score<'a>(
        &'a self,
        request: &'a RelevanceRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Option<Vec<f32>>>;
}

/// Accept only a complete list of scores from zero to one.
#[must_use]
pub fn scored(scores: Vec<f32>, items: usize) -> Option<Vec<f32>> {
    let sound = scores.iter().all(|score| (0.0..=1.0).contains(score));
    (sound && scores.len() == items).then_some(scores)
}

#[cfg(test)]
#[test]
fn a_partial_or_impossible_list_of_scores_is_no_advice() {
    assert_eq!(scored(vec![0.0, 1.0], 2), Some(vec![0.0, 1.0]));
    for bad in [&[0.5][..], &[0.1, 0.2, 0.3], &[0.1, 1.2], &[0.1, f32::NAN]] {
        assert_eq!(scored(bad.to_vec(), 2), None, "{bad:?}");
    }
}
