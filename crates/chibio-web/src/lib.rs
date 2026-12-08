//! # chibio-web — the stateless web service (WP 5.1; REFACTORING.md §5.6)
//!
//! * [`api`]: `/api/v1`, the lasting JSON interface, a thin layer over the
//!   supervisor's `ControlService` and the reactors' `ReactorControl`
//!   (async chibio-rpc clients, see [`backend`]).
//! * [`legacy`]: the best-effort adapter for the legacy UI
//!   (`templates/index.html`, `static/`), with the variable mapping in
//!   [`legacy_map`]. Documented in docs/UI-ADAPTER.md.
//!
//! The service keeps no experiment data: the only process-local state is the
//! legacy UI's selected device, terminal text and a few remembered settings.

pub mod api;
pub mod backend;
pub mod error;
pub mod legacy;
pub mod legacy_map;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use tower_http::services::ServeDir;

/// Shared state of all handlers.
pub struct AppState {
    pub backend: backend::Backend,
    pub legacy: legacy::LegacyState,
    /// Directory holding `templates/index.html` and `static/`.
    pub web_root: PathBuf,
}

impl AppState {
    /// A state talking to the supervisor on `supervisor_socket` (reactor
    /// sockets come from the supervisor's reactor list).
    pub fn new(supervisor_socket: impl Into<PathBuf>, web_root: impl Into<PathBuf>) -> Arc<Self> {
        Arc::new(AppState {
            backend: backend::Backend::new(supervisor_socket),
            legacy: legacy::LegacyState::default(),
            web_root: web_root.into(),
        })
    }
}

/// The complete router: `/api/v1`, the legacy routes and `/static`.
pub fn router(state: Arc<AppState>) -> Router {
    let static_dir = state.web_root.join("static");
    Router::new()
        .nest("/api/v1", api::router())
        .merge(legacy::router())
        .nest_service("/static", ServeDir::new(static_dir))
        .with_state(state)
}

/// Finds the directory with `templates/index.html`: `explicit`, `$CHIBIO_WEB_ROOT`,
/// the current directory, `/root/chibio`, then the ancestors of the executable
/// (so `target/release/chibio-web` inside the repository finds the repository).
pub fn find_web_root(explicit: Option<&Path>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = vec![];
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }
    if let Some(p) = std::env::var_os("CHIBIO_WEB_ROOT") {
        candidates.push(PathBuf::from(p));
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd);
    }
    candidates.push(PathBuf::from("/root/chibio"));
    if let Ok(exe) = std::env::current_exe() {
        candidates.extend(exe.ancestors().skip(1).map(Path::to_path_buf));
    }
    candidates.into_iter().find(|c| c.join("templates").join("index.html").is_file())
}
