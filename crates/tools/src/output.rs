//! Limits on the output a worker returns. The record masks the whole result
//! and then chooses the part a model sees with `psyche_types::output`.

/// Hard limit for retained tool data, before masking.
pub const MAX_BYTES: usize = 8 * 1024 * 1024;
