// SPDX-License-Identifier: MIT
use crate::{BoxFuture, Cancel};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    Stored,
    Asked,
}

/// Turns text into vectors. The host chooses the model. Vectors of different names are never compared.
pub trait Embed: Send + Sync {
    fn name(&self) -> &str;
    fn dims(&self) -> usize;
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortError(pub String);
