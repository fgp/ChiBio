//! # chibio-web — the stateless web service (REFACTORING.md §5.6; the UI
//! redesign is planned in docs/UI-REDESIGN.md)
//!
//! * [`api`]: `/api/v2`, the JSON interface, a thin layer over the
//!   supervisor's `ControlService` and the reactors' `ReactorControl`
//!   (async chibio-rpc clients, see [`backend`]).
//! * [`assets`]: the frontend (`web/`), embedded or from `--web-root`.
//! * [`stream`]: the live stream (`/api/v2/stream`, SSE) and state snapshot
//!   (`/api/v2/state`), fed by one shared poller.
//!
//! The service keeps no experiment data.

pub mod api;
pub mod assets;
pub mod backend;
pub mod error;
pub mod manual;
pub mod stream;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;

/// Shared state of all handlers.
pub struct AppState {
    pub backend: backend::Backend,
    pub hub: stream::Hub,
    /// Manual-control sessions of the open stream connections (B8).
    pub sessions: manual::Sessions,
    /// Serve the frontend from this directory instead of the embedded copy.
    pub web_root: Option<PathBuf>,
}

impl AppState {
    /// A state talking to the supervisor on `supervisor_socket` (reactor
    /// sockets come from the supervisor's reactor list).
    pub fn new(supervisor_socket: impl Into<PathBuf>) -> Arc<Self> {
        Self::with_poll_interval(supervisor_socket, stream::POLL_INTERVAL)
    }

    /// As [`new`](Self::new) with another poll interval of the live stream.
    pub fn with_poll_interval(supervisor_socket: impl Into<PathBuf>, interval: Duration) -> Arc<Self> {
        Self::with_options(supervisor_socket, interval, None)
    }

    /// All options: poll interval of the live stream, frontend directory.
    pub fn with_options(supervisor_socket: impl Into<PathBuf>, interval: Duration, web_root: Option<PathBuf>) -> Arc<Self> {
        Arc::new(AppState {
            backend: backend::Backend::new(supervisor_socket),
            hub: stream::Hub::new(interval),
            sessions: manual::Sessions::default(),
            web_root,
        })
    }
}

/// The complete router: `/api/v2` and the frontend.
pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .nest("/api/v2", api::router())
        .route("/api", axum::routing::any(|| async { error::ApiError::not_found("no such endpoint") }))
        .route("/api/{*rest}", axum::routing::any(|| async { error::ApiError::not_found("no such endpoint") }))
        .fallback(assets::serve)
        .with_state(state)
}
