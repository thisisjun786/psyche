// SPDX-License-Identifier: MIT
//! Read-only estimates. No variant represents permission, a commit, or a route.
use crate::{At, Owner, Usage};
use alloc::{collections::BTreeSet, string::String, vec::Vec};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct JudgmentScope {
    pub owner: Owner,
    pub visibility_scope: String,
    pub reference_timestamp: At,
    pub source_revision: u64,
    pub model_path: String,
    pub deadline: At,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Primitive {
    Choice {
        options: Vec<String>,
    },
    Noul,
    Score {
        grades: Vec<i32>,
    },
    /// Opaque image references within this visibility scope.
    Box {
        images: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct JudgmentQuestion {
    pub id: u64,
    pub scope: JudgmentScope,
    pub prompt: String,
    pub primitive: Primitive,
    pub min_confidence: f32,
    /// Resolve dependencies in the caller before creating a fresh batch.
    pub depends_on: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JudgmentBatchRequest {
    pub questions: Vec<JudgmentQuestion>,
}

impl JudgmentBatchRequest {
    pub fn validate(&self) -> Result<(), JudgmentError> {
        let invalid = JudgmentError::InvalidRequest;
        let scope = &self.questions.first().ok_or(invalid)?.scope;
        if scope.visibility_scope.trim().is_empty() || scope.model_path.trim().is_empty() {
            return Err(invalid);
        }
        let mut ids = BTreeSet::new();
        for q in &self.questions {
            if &q.scope != scope
                || !ids.insert(q.id)
                || q.depends_on.is_some()
                || q.prompt.trim().is_empty()
                || !probability(q.min_confidence)
            {
                return Err(invalid);
            }
            let valid = match &q.primitive {
                Primitive::Noul => true,
                Primitive::Choice { options } => {
                    options.len() >= 2
                        && options.iter().all(|s| !s.trim().is_empty())
                        && options.iter().collect::<BTreeSet<_>>().len() == options.len()
                }
                Primitive::Score { grades } => {
                    grades.len() >= 2 && grades.windows(2).all(|g| g[0] < g[1])
                }
                Primitive::Box { images } => {
                    !images.is_empty() && images.iter().all(|s| !s.trim().is_empty())
                }
            };
            if !valid {
                return Err(invalid);
            }
        }
        Ok(())
    }
}

/// Distributions are in request order. Box coordinates are normalized
/// left, top, right and bottom, with a zero-based image index.
#[derive(Clone, Debug, PartialEq)]
pub enum Judgment {
    Choice {
        probabilities: Vec<f32>,
    },
    Noul {
        yes: f32,
    },
    Score {
        probabilities: Vec<f32>,
    },
    Box {
        image_index: usize,
        bounds: [f32; 4],
        confidence: f32,
    },
}

fn probability(p: f32) -> bool {
    (0.0..=1.0).contains(&p)
}

fn distribution(ps: &[f32], count: usize) -> Option<f32> {
    if ps.len() != count
        || !ps.iter().copied().all(probability)
        || (ps.iter().map(|&p| f64::from(p)).sum::<f64>() - 1.0).abs() > 1e-5
    {
        return None;
    }
    ps.iter().copied().reduce(f32::max)
}

impl Judgment {
    pub fn expected_value(&self, grades: &[i32]) -> Option<f64> {
        let Self::Score { probabilities } = self else {
            return None;
        };
        distribution(probabilities, grades.len())?;
        Some(
            probabilities
                .iter()
                .zip(grades)
                .map(|(&p, &g)| f64::from(p) * f64::from(g))
                .sum(),
        )
    }

    /// Validate provider output against the original question before ranking.
    pub fn confidence(&self, primitive: &Primitive) -> Option<f32> {
        match (self, primitive) {
            (Self::Choice { probabilities }, Primitive::Choice { options }) => {
                distribution(probabilities, options.len())
            }
            (Self::Score { probabilities }, Primitive::Score { grades }) => {
                distribution(probabilities, grades.len())
            }
            (Self::Noul { yes }, Primitive::Noul) if probability(*yes) => Some(yes.max(1.0 - yes)),
            (
                Self::Box {
                    image_index,
                    bounds: [l, t, r, b],
                    confidence,
                },
                Primitive::Box { images },
            ) if *image_index < images.len()
                && l < r
                && t < b
                && [*l, *t, *r, *b, *confidence].into_iter().all(probability) =>
            {
                Some(*confidence)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackReason {
    BudgetDeferred(crate::BudgetStop),
    Unconfigured,
    TimedOut,
    LowConfidence,
    UnsupportedPrimitive,
    InvalidResponse,
    Transient,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JudgmentError {
    InvalidRequest,
    Cancelled,
    StaleRevision,
    GatewayOutage,
}

pub type JudgmentOutcome = Result<Judgment, FallbackReason>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JudgmentUsage {
    pub tokens: Usage,
    /// Millionths of a US dollar, absent if the gateway did not report cost.
    pub cost_micros: Option<u64>,
}

/// The gateway owns health classification across calls and sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderError {
    /// The provider spends a budget of its own, and that budget is closed.
    BudgetDeferred(crate::BudgetStop),
    Transient,
    GatewayOutage,
}

/// Report known usage even if the send failed after billing.
#[derive(Clone, Debug, PartialEq)]
pub struct JudgmentResponse {
    pub answers: Result<Vec<(u64, Judgment)>, ProviderError>,
    pub usage: Option<JudgmentUsage>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn only_matching_distributions_and_in_frame_boxes_have_confidence() {
        let score = Primitive::Score { grades: vec![0, 1] };
        for probabilities in [
            vec![1.0],
            vec![0.7, 0.2],
            vec![-0.2, 1.2],
            vec![f32::NAN, 1.0],
        ] {
            assert_eq!(Judgment::Score { probabilities }.confidence(&score), None);
        }
        assert_eq!(Judgment::Noul { yes: 1.0 }.confidence(&score), None);
        assert_eq!(
            Judgment::Noul { yes: 0.01 }.confidence(&Primitive::Noul),
            Some(0.99)
        );
        let image = Primitive::Box {
            images: vec!["one".into()],
        };
        for (image_index, bounds) in [
            (1, [0., 0., 1., 1.]),
            (0, [0., 0., 1., 2.]),
            (0, [0.6, 0., 0.2, 1.]),
        ] {
            assert_eq!(
                Judgment::Box {
                    image_index,
                    bounds,
                    confidence: 0.9
                }
                .confidence(&image),
                None
            );
        }
    }
}
