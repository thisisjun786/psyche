// SPDX-License-Identifier: AGPL-3.0-only
use crate::{BoxFuture, Cancel};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    Stored,
    Asked,
}

/// Where a vector belongs. Vectors of different spaces cannot be compared,
/// also when their lengths happen to match.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Space {
    pub name: String,
    pub dims: usize,
}

/// A vector that knows its space.
#[derive(Clone, Debug, PartialEq)]
pub struct Embedding {
    space: Arc<Space>,
    values: Vec<f32>,
}

impl Embedding {
    /// # Errors
    /// Fails if the length does not fit the space, or a value is not finite.
    pub fn new(space: Arc<Space>, values: Vec<f32>) -> Result<Self, PortError> {
        if values.len() != space.dims || !values.iter().all(|x| x.is_finite()) {
            return Err(PortError("A vector does not fit its model".into()));
        }
        Ok(Self { space, values })
    }

    #[must_use]
    pub fn space(&self) -> &Space {
        &self.space
    }

    #[must_use]
    pub fn values(&self) -> &[f32] {
        &self.values
    }

    /// The cosine of the angle between two vectors of one space.
    ///
    /// # Errors
    /// Fails if the vectors come from different models, or one has no direction.
    pub fn similarity(&self, other: &Self) -> Result<f64, PortError> {
        if self.space != other.space {
            return Err(PortError(
                "Vectors of different embedding models cannot be compared".into(),
            ));
        }
        let dot = |a: &[f32], b: &[f32]| -> f64 {
            let pairs = a.iter().zip(b);
            pairs.map(|(x, y)| f64::from(*x) * f64::from(*y)).sum()
        };
        let length = (dot(&self.values, &self.values) * dot(&other.values, &other.values)).sqrt();
        let cosine = dot(&self.values, &other.values) / length;
        if !cosine.is_finite() {
            return Err(PortError("An empty vector has no direction".into()));
        }
        Ok(cosine)
    }
}

/// Turns text into vectors. The host chooses the model. Vectors of different names are never compared.
pub trait Embed: Send + Sync {
    /// Names the model and everything else that changes its vectors.
    fn name(&self) -> &str;
    fn dims(&self) -> usize;

    /// The cosine below which a stored text has nothing to do with a question.
    /// Each model has its own. `None` if nobody has measured it.
    fn floor(&self) -> Option<f32> {
        None
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>>;

    /// Like `embed` for stored text, but hands over each vector with the place
    /// of its text as soon as it is there. A model that sends the texts in parts
    /// overrides this, so that a part that fails, or a caller that stops
    /// waiting, costs only the vectors that are still missing.
    fn embed_each<'a>(
        &'a self,
        texts: &'a [String],
        cancel: &'a Cancel,
        ready: &'a mut (dyn FnMut(usize, Vec<f32>) + Send),
    ) -> BoxFuture<'a, Result<(), PortError>> {
        Box::pin(async move {
            let vectors = self.embed(texts, Use::Stored, cancel).await?;
            // A short answer does not tell which text was skipped.
            if vectors.len() != texts.len() {
                return Err(PortError("The embedding model skipped a text".into()));
            }
            for (place, vector) in vectors.into_iter().enumerate() {
                ready(place, vector);
            }
            Ok(())
        })
    }

    fn space(&self) -> Space {
        Space {
            name: self.name().into(),
            dims: self.dims(),
        }
    }

    /// Like `embed`, but each vector refuses to be compared with one of
    /// another model.
    fn embeddings<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Embedding>, PortError>> {
        Box::pin(async move {
            let vectors = self.embed(texts, purpose, cancel).await?;
            if vectors.len() != texts.len() {
                return Err(PortError("The embedding model skipped a text".into()));
            }
            let space = Arc::new(self.space());
            let typed = vectors.into_iter();
            typed.map(|v| Embedding::new(space.clone(), v)).collect()
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortError(pub String);

impl std::fmt::Display for PortError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for PortError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn vector(name: &str, values: &[f32]) -> Result<Embedding, PortError> {
        let space = Space {
            name: name.into(),
            dims: 2,
        };
        Embedding::new(Arc::new(space), values.to_vec())
    }

    #[test]
    fn vectors_of_two_models_are_never_compared() {
        let stored = vector("model-a", &[1.0, 0.0]).unwrap();
        let near = vector("model-a", &[2.0, 0.0]).unwrap();
        assert!((stored.similarity(&near).unwrap() - 1.0).abs() < 1e-9);
        // The length matches, the meaning does not.
        let foreign = vector("model-b", &[1.0, 0.0]).unwrap();
        assert!(stored.similarity(&foreign).is_err());
        assert!(
            stored
                .similarity(&vector("model-a", &[0.0, 0.0]).unwrap())
                .is_err()
        );
        assert!(vector("model-a", &[1.0]).is_err());
        assert!(vector("model-a", &[1.0, f32::NAN]).is_err());
    }
}
