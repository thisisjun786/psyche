// SPDX-License-Identifier: AGPL-3.0-only
//! Advisory location evidence only. A match never grants permission or runs a tool.

use psyche_outlets::{
    Cancel,
    judgment::{
        FallbackReason, Judgment, JudgmentBatchRequest, JudgmentOutlet, JudgmentQuestion,
        JudgmentScope, Primitive,
    },
};

const MIN_CONFIDENCE: f32 = 0.8;

/// Half-open pixel rectangle relative to the visible viewport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Bounds {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

/// Host observation from the DOM or screen. Advance the revision on replacement
/// even when a new element reuses an id and occupies the same pixels.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Element {
    pub id: String,
    pub revision: u64,
    pub bounds: Bounds,
    /// Width and height in the same pixels as the bounds.
    pub viewport: (u32, u32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Location {
    Disabled,
    Unverified,
    Matched(Bounds),
}

/// The host must resolve the requested id against the live surface on each call.
/// Bind the opaque viewport image to the same scope and revision as the lookup.
pub async fn verify_location(
    outlet: &dyn JudgmentOutlet,
    scope: &JudgmentScope,
    cancel: &Cancel,
    id: &str,
    image: &str,
    mut read: impl FnMut(&str) -> Option<Element>,
) -> Location {
    // Bound the strings copied into both questions before formatting or scanning.
    if cancel.is_cancelled()
        || [
            id,
            image,
            &scope.visibility_scope,
            &scope.model_path,
            scope.owner.product(),
            scope.owner.person(),
            scope.owner.agent(),
        ]
        .iter()
        .any(|s| s.len() > 4096 || s.trim().is_empty())
    {
        return Location::Unverified;
    }
    let Some(target) = read(id) else {
        return Location::Unverified;
    };
    let bounds = target.bounds;
    let (width, height) = target.viewport;
    // Beyond 2^24, adjacent pixel edges can have the same f32 representation.
    if target.id != id
        || target.revision != scope.source_revision
        || width.max(height) > 1 << 24
        || bounds.left >= bounds.right
        || bounds.top >= bounds.bottom
        || bounds.right > width
        || bounds.bottom > height
        || cancel.is_cancelled()
    {
        return Location::Unverified;
    }

    let question = |number, primitive, prompt| JudgmentQuestion {
        id: number,
        scope: scope.clone(),
        prompt,
        primitive,
        min_confidence: MIN_CONFIDENCE,
        depends_on: None,
    };
    let position = Primitive::Box {
        images: vec![image.to_owned()],
    };
    let request = JudgmentBatchRequest {
        questions: vec![
            question(
                1,
                position.clone(),
                format!("Locate element {id:?} in image {image:?}."),
            ),
            question(
                2,
                Primitive::Noul,
                format!("Is element {id:?} visible in image {image:?}?"),
            ),
        ],
    };
    let Ok(answers) = outlet.judge(request, cancel).await else {
        return Location::Unverified;
    };
    if cancel.is_cancelled() {
        return Location::Unverified;
    }
    let (prediction, yes) = match answers.as_slice() {
        [Err(FallbackReason::UnsupportedPrimitive), _] => return Location::Disabled,
        [Ok(prediction), Ok(Judgment::Noul { yes })] => (prediction, *yes),
        _ => return Location::Unverified,
    };
    let Judgment::Box {
        bounds: predicted, ..
    } = prediction
    else {
        return Location::Unverified;
    };
    // Compare canonical normalized edges without rounding near misses into matches.
    let expected = [
        bounds.left as f32 / width as f32,
        bounds.top as f32 / height as f32,
        bounds.right as f32 / width as f32,
        bounds.bottom as f32 / height as f32,
    ];
    if !(MIN_CONFIDENCE..=1.0).contains(&yes)
        || !prediction
            .confidence(&position)
            .is_some_and(|p| p >= MIN_CONFIDENCE)
        || *predicted != expected
        || read(id).as_ref() != Some(&target)
        || cancel.is_cancelled()
    {
        return Location::Unverified;
    }
    Location::Matched(bounds)
}
