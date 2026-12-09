//! # chibio-rpc — tarpc wiring (WP 2.1; docs/RPC.md)
//!
//! Carries the `chibio-api` service traits (`Controller`, `Reactor`,
//! `HalAdmin`, `ReactorControl`, `ControlService`) over tarpc on Unix sockets
//! with the JSON codec.
//!
//! | Module | Contents |
//! |---|---|
//! | [`service`] | the tarpc service definitions (`HalService`, `ReactorService`, `SupervisorService`) |
//! | [`sock`] | binding sockets (directory, stale socket removal, permissions) |
//! | [`server`] | serving `Arc<dyn Trait>` implementations (blocking code runs on `spawn_blocking`) |
//! | [`client`] | reconnecting async clients and blocking facades that implement the sync traits |
//! | [`runtime`] | the per-process RPC tokio runtime |
//! | [`error`] | transport error to `HalError` / `ControlError` mapping |
//!
//! Servers are started from plain `main` threads with
//! `RpcRuntime::new()` + [`server::serve_hal`] etc.; blocking facades such as
//! [`client::HalClient`] are used from plain threads.

pub mod client;
pub mod error;
pub mod pidlock;
pub mod runtime;
pub mod server;
pub mod service;
pub mod sock;

use std::path::{Path, PathBuf};
use std::time::Duration;

use chibio_api::ids::DeviceId;

pub use service::{
    HalService, HalServiceClient, ReactorService, ReactorServiceClient, SupervisorService, SupervisorServiceClient,
};

/// Resolves the socket directory: `explicit` (a `--socket-dir` argument) if
/// given, else `$CHIBIO_SOCKET_DIR`, else [`DEV_SOCKET_DIR`].
pub fn socket_dir(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    match std::env::var_os(SOCKET_DIR_ENV) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => PathBuf::from(DEV_SOCKET_DIR),
    }
}

// ---------------------------------------------------------------------------
// Sockets
// ---------------------------------------------------------------------------

/// Default socket directory during development (D7).
pub const DEV_SOCKET_DIR: &str = "/tmp/chibio";
/// Socket directory in production (systemd `RuntimeDirectory=chibio`; needs
/// permission, D7).
pub const PROD_SOCKET_DIR: &str = "/run/chibio";
/// Environment variable overriding the socket directory for every binary.
pub const SOCKET_DIR_ENV: &str = "CHIBIO_SOCKET_DIR";

/// `<dir>/hal.sock` — served by `chibio-hal`.
pub fn hal_socket(dir: &Path) -> PathBuf {
    dir.join("hal.sock")
}

/// `<dir>/control.sock` — served by `chibio-supervisor`.
pub fn control_socket(dir: &Path) -> PathBuf {
    dir.join("control.sock")
}

/// `<dir>/reactor-<device-id>.sock` — served by `chibio-reactor --device <id>`.
pub fn reactor_socket(dir: &Path, device: &DeviceId) -> PathBuf {
    dir.join(format!("reactor-{device}.sock"))
}

/// The lock file a `chibio-reactor` holds for its whole life (with its pid
/// inside): at most one process per device touches its files, and the
/// supervisor adopts the holder instead of spawning a second process
/// ([`pidlock`]).
pub fn reactor_lock(dir: &Path, device: &DeviceId) -> PathBuf {
    dir.join(format!("reactor-{device}.lock"))
}

// ---------------------------------------------------------------------------
// Deadlines (docs/RPC.md "Deadlines"); callers may override per call.
// ---------------------------------------------------------------------------

/// Default deadlines per method group.
pub mod deadlines {
    use super::Duration;
    /// Cheap calls served from memory (info, devices, health, status, ping,
    /// variables, set_variable, history, records, time_status, list_*).
    pub const FAST: Duration = Duration::from_secs(2);
    /// HAL actuator and lease calls (acquire, renew, release, set_outputs,
    /// run_pump, stop_pumps, all_off, force_release).
    pub const ACTUATE: Duration = Duration::from_secs(3);
    /// `read_temperatures`.
    pub const TEMPERATURES: Duration = Duration::from_secs(3);
    /// `measure_spectrum` (≤ 2 s of work plus queueing behind other ops).
    pub const SPECTRUM: Duration = Duration::from_secs(10);
    /// `ReactorControl::measure` / `calibrate_od` (`measure_od(n)` takes
    /// n × ≈ 1 s).
    pub const MEASURE: Duration = Duration::from_secs(30);
    /// `scan`, `reset_fault`, `rescan`.
    pub const SCAN: Duration = Duration::from_secs(35);
    /// `configure`, `start`, `confirm_time`, `create_experiment`,
    /// `set_reactor_name`, `restart_reactor`, `reset_heater_lock`.
    pub const LIFECYCLE: Duration = Duration::from_secs(15);
    /// `stop`, `join_experiment`, `leave_experiment`.
    pub const STOP: Duration = Duration::from_secs(60);
    /// `end_experiment`, `export_csv`.
    pub const LONG: Duration = Duration::from_secs(120);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_paths() {
        let d = Path::new(DEV_SOCKET_DIR);
        let id = DeviceId::new("49163623021729157794").unwrap();
        assert_eq!(reactor_socket(d, &id), Path::new("/tmp/chibio/reactor-49163623021729157794.sock"));
        assert_eq!(hal_socket(d), Path::new("/tmp/chibio/hal.sock"));
    }
}
