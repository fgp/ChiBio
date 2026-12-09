//! # chibio-web — the stateless web service (REFACTORING.md §5.6; the UI
//! redesign is planned in docs/UI-REDESIGN.md)
//!
//! * [`api`]: `/api/v2`, the JSON interface, a thin layer over the
//!   supervisor's `ControlService` and the reactors' `ReactorControl`
//!   (async chibio-rpc clients, see [`backend`]).
//! * [`stream`]: the live stream (`/api/v2/stream`, SSE) and state snapshot
//!   (`/api/v2/state`), fed by one shared poller.
//!
//! The service keeps no experiment data.

pub mod api;
pub mod backend;
pub mod error;
pub mod stream;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;

/// Shared state of all handlers.
pub struct AppState {
    pub backend: backend::Backend,
    pub hub: stream::Hub,
}

impl AppState {
    /// A state talking to the supervisor on `supervisor_socket` (reactor
    /// sockets come from the supervisor's reactor list).
    pub fn new(supervisor_socket: impl Into<PathBuf>) -> Arc<Self> {
        Self::with_poll_interval(supervisor_socket, stream::POLL_INTERVAL)
    }

    /// As [`new`](Self::new) with another poll interval of the live stream.
    pub fn with_poll_interval(supervisor_socket: impl Into<PathBuf>, interval: Duration) -> Arc<Self> {
        Arc::new(AppState { backend: backend::Backend::new(supervisor_socket), hub: stream::Hub::new(interval) })
    }
}

/// The complete router: `/api/v2`.
pub fn router(state: Arc<AppState>) -> Router {
    Router::new().nest("/api/v2", api::router()).with_state(state)
}
