//! HTTP error mapping: every failure becomes a JSON body
//! `{"error": {"kind": "...", "message": "...", ...fields of the ControlError}}`.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chibio_api::control::ControlError;
use chibio_api::hal::HalError;
use serde_json::{Value, json};

/// An error to send to the client.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub body: Value,
}

pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    pub fn new(status: StatusCode, kind: &str, message: impl Into<String>) -> Self {
        ApiError { status, body: json!({"error": {"kind": kind, "message": message.into()}}) }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        ApiError::new(StatusCode::BAD_REQUEST, "invalid_argument", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        ApiError::new(StatusCode::NOT_FOUND, "not_found", message)
    }

    /// A legacy feature the adapter cannot provide.
    pub fn unsupported(message: impl Into<String>) -> Self {
        ApiError::new(StatusCode::NOT_IMPLEMENTED, "unsupported", message)
    }

    /// `kind` of the error body.
    pub fn kind(&self) -> &str {
        self.body["error"]["kind"].as_str().unwrap_or("")
    }

    /// `message` of the error body.
    pub fn message(&self) -> &str {
        self.body["error"]["message"].as_str().unwrap_or("")
    }
}

/// The HTTP status for a [`ControlError`].
pub fn status_of(e: &ControlError) -> StatusCode {
    use ControlError::*;
    match e {
        NotFound { .. } | UnknownVariable { .. } => StatusCode::NOT_FOUND,
        InvalidArgument { .. } | OutOfRange { .. } | TypeMismatch { .. } => StatusCode::BAD_REQUEST,
        ReadOnly { .. } => StatusCode::FORBIDDEN,
        ResourceBusy { .. } | InvalidState { .. } | NoExperiment | ExperimentActive { .. } | ClockUnconfirmed => {
            StatusCode::CONFLICT
        }
        Script { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        Hal { error } => match error {
            HalError::Absent { .. } => StatusCode::NOT_FOUND,
            HalError::Faulted { .. } | HalError::LeaseConflict { .. } | HalError::HeaterLocked { .. } => {
                StatusCode::CONFLICT
            }
            HalError::InvalidArgument { .. } => StatusCode::BAD_REQUEST,
            HalError::Bus { .. } => StatusCode::BAD_GATEWAY,
            HalError::Unavailable { .. } => StatusCode::SERVICE_UNAVAILABLE,
            HalError::Timeout { .. } => StatusCode::GATEWAY_TIMEOUT,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        },
        Unavailable { .. } => StatusCode::SERVICE_UNAVAILABLE,
        Timeout { .. } => StatusCode::GATEWAY_TIMEOUT,
        Io { .. } | Internal { .. } => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

impl From<ControlError> for ApiError {
    fn from(e: ControlError) -> Self {
        let mut v = serde_json::to_value(&e).unwrap_or_else(|_| json!({"kind": "internal"}));
        if let Value::Object(m) = &mut v {
            m.insert("message".into(), Value::String(e.to_string()));
        }
        ApiError { status: status_of(&e), body: json!({ "error": v }) }
    }
}

impl From<HalError> for ApiError {
    fn from(e: HalError) -> Self {
        ControlError::from(e).into()
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.body)).into_response()
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind(), self.message())
    }
}
