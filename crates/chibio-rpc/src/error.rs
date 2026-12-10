//! Mapping of transport-level failures to the domain error enums
//! (docs/design.md, "Errors"). Domain errors travel inside the response and are never
//! touched.

use chibio_api::control::ControlError;
use chibio_api::hal::HalError;

/// A domain error type that can express "the transport failed".
pub trait RpcErrorKind: Sized + Send + 'static {
    /// The server or socket is unreachable, or the connection broke: the
    /// outcome of the call is unknown.
    fn unavailable(message: String) -> Self;
    /// The deadline expired. The operation may still complete.
    fn timeout(message: String) -> Self;
    /// A bug on the serving side (a handler panicked, the server rejected the
    /// request).
    fn internal(message: String) -> Self;
}

impl RpcErrorKind for HalError {
    fn unavailable(message: String) -> Self {
        HalError::Unavailable { message }
    }
    fn timeout(message: String) -> Self {
        HalError::Timeout { message }
    }
    fn internal(message: String) -> Self {
        HalError::Internal { message }
    }
}

impl RpcErrorKind for ControlError {
    fn unavailable(message: String) -> Self {
        ControlError::Unavailable { message }
    }
    fn timeout(message: String) -> Self {
        ControlError::Timeout { message }
    }
    fn internal(message: String) -> Self {
        ControlError::Internal { message }
    }
}
