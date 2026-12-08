//! Small shared error types. The domain error enums live next to their
//! traits: [`crate::hal::HalError`], [`crate::backend::BackendError`],
//! [`crate::control::ControlError`].

use serde::{Deserialize, Serialize};

/// A string could not be parsed into one of the identity types.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("invalid {what}: {input:?}")]
pub struct ParseError {
    /// The type that was being parsed, e.g. `"Slot"`.
    pub what: String,
    /// The rejected input (truncated to 80 characters).
    pub input: String,
}

impl ParseError {
    pub(crate) fn new(what: &str, input: &str) -> Self {
        ParseError { what: what.to_string(), input: input.chars().take(80).collect() }
    }
}
