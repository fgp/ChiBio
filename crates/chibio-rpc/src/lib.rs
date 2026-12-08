//! # chibio-rpc — tarpc wiring (WP 2.1; docs/RPC.md)
//!
//! **Status: Phase 1 sketch.** This crate currently holds the tarpc service
//! definitions (compile-checked against the `chibio-api` DTOs), the socket
//! path convention and the default deadlines. WP 2.1 adds the server helpers,
//! the reconnecting clients, the error mapping and the blocking facades that
//! implement the `chibio-api` traits (`Controller`, `Reactor`, `HalAdmin`,
//! `ReactorControl`, `ControlService`).
//!
//! The services mirror the sync traits 1:1, with these mechanical changes:
//! arguments are owned, `Reactor` methods take the `DeviceId` as first
//! argument (the HAL serves all devices on one socket), and the HAL's three
//! traits are one service.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chibio_api::clock::EpochMs;
use chibio_api::control::*;
use chibio_api::hal::*;
use chibio_api::ids::*;
use chibio_api::time::TimeStatus;
use chibio_api::vars::{VarName, VarSnapshot, Value};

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

// ---------------------------------------------------------------------------
// Service definitions
// ---------------------------------------------------------------------------

/// The HAL (`hal.sock`): `Controller` + `Reactor` (per device) + `HalAdmin`.
#[tarpc::service]
pub trait HalService {
    // Controller
    async fn devices() -> HalResult<Vec<ReactorInfo>>;
    async fn scan() -> HalResult<ScanResult>;
    async fn health() -> HalResult<HalHealth>;
    // Reactor
    async fn info(device: DeviceId) -> HalResult<ReactorInfo>;
    async fn acquire(device: DeviceId, holder: String, resources: Vec<Resource>, duration: Duration) -> HalResult<LeaseGrant>;
    async fn renew(device: DeviceId, lease: LeaseId, duration: Duration) -> HalResult<LeaseGrant>;
    async fn release(device: DeviceId, lease: LeaseId) -> HalResult<()>;
    async fn set_outputs(device: DeviceId, lease: LeaseId, levels: Vec<OutputLevel>, ttl: Option<Duration>) -> HalResult<()>;
    async fn run_pump(device: DeviceId, lease: LeaseId, pump: PumpId, direction: Direction, duration: Duration) -> HalResult<()>;
    async fn stop_pumps(device: DeviceId, lease: LeaseId) -> HalResult<()>;
    async fn read_temperatures(device: DeviceId) -> HalResult<Temperatures>;
    async fn measure_spectrum(device: DeviceId, request: SpectrumRequest) -> HalResult<Spectrum>;
    // HalAdmin
    async fn force_release(device: DeviceId, holder_prefix: Option<String>) -> HalResult<u32>;
    async fn all_off(device: DeviceId) -> HalResult<()>;
    async fn all_off_everywhere() -> HalResult<()>;
    async fn reset_fault(device: DeviceId) -> HalResult<ReactorInfo>;
    async fn reset_heater_lock(device: DeviceId) -> HalResult<()>;
}

/// One reactor process (`reactor-<id>.sock`): `ReactorControl`.
#[tarpc::service]
pub trait ReactorService {
    async fn ping() -> ControlResult<PingInfo>;
    async fn status() -> ControlResult<ReactorStatus>;
    async fn variables() -> ControlResult<VarSnapshot>;
    async fn set_variable(name: VarName, value: Value) -> ControlResult<Value>;
    async fn release_manual(resource: String) -> ControlResult<()>;
    async fn script_state(script: String) -> ControlResult<serde_json::Map<String, serde_json::Value>>;
    async fn configure(config: RunConfig) -> ControlResult<()>;
    async fn start() -> ControlResult<()>;
    async fn stop() -> ControlResult<()>;
    async fn history(query: HistoryQuery) -> ControlResult<History>;
    async fn records(query: RecordQuery) -> ControlResult<RecordPage>;
    async fn measure(request: MeasureRequest) -> ControlResult<MeasureResult>;
    async fn calibrate_od(request: CalibrateOd) -> ControlResult<OdCalibration>;
    async fn join_experiment(experiment: ExperimentRef) -> ControlResult<()>;
    async fn leave_experiment() -> ControlResult<()>;
}

/// The supervisor (`control.sock`): `ControlService`.
#[tarpc::service]
pub trait SupervisorService {
    async fn list_reactors() -> ControlResult<Vec<ReactorEntry>>;
    async fn rescan() -> ControlResult<ScanResult>;
    async fn health() -> ControlResult<SystemHealth>;
    async fn restart_reactor(device: DeviceId) -> ControlResult<()>;
    async fn time_status() -> ControlResult<TimeStatus>;
    async fn confirm_time(now: EpochMs) -> ControlResult<TimeStatus>;
    async fn set_reactor_name(device: DeviceId, name: Option<String>) -> ControlResult<()>;
    async fn create_experiment(request: CreateExperiment) -> ControlResult<ExperimentInfo>;
    async fn current_experiment() -> ControlResult<Option<ExperimentInfo>>;
    async fn list_experiments() -> ControlResult<Vec<ExperimentInfo>>;
    async fn end_experiment() -> ControlResult<ExperimentInfo>;
    async fn export_csv(request: ExportRequest) -> ControlResult<ExportResult>;
    async fn reset_fault(device: DeviceId) -> ControlResult<()>;
    async fn reset_heater_lock(device: DeviceId) -> ControlResult<()>;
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
