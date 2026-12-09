//! # chibio-web — the stateless web service (REFACTORING.md §5.6; the UI
//! redesign is planned in docs/UI-REDESIGN.md)
//!
//! * [`api`]: `/api/v2`, the JSON interface, a thin layer over the
//!   supervisor's `ControlService` and the reactors' `ReactorControl`
//!   (async chibio-rpc clients, see [`backend`]).
//!
//! The service keeps no experiment data.

pub mod api;
pub mod backend;
pub mod error;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;

/// Shared state of all handlers.
pub struct AppState {
    pub backend: backend::Backend,
}

impl AppState {
    /// A state talking to the supervisor on `supervisor_socket` (reactor
    /// sockets come from the supervisor's reactor list).
    pub fn new(supervisor_socket: impl Into<PathBuf>) -> Arc<Self> {
        Arc::new(AppState { backend: backend::Backend::new(supervisor_socket) })
    }
}

/// The complete router: `/api/v2`.
pub fn router(state: Arc<AppState>) -> Router {
    Router::new().nest("/api/v2", api::router()).with_state(state)
}
