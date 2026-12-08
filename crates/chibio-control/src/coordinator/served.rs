//! [`Served`]: the coordinator as served over RPC (`chibio-reactor`).
//!
//! RPC handlers run on tokio's blocking pool (docs/RPC.md §2). The blocking
//! HAL client (`chibio_rpc::client::HalClient`) refuses to run inside a tokio
//! runtime context, which includes those threads, so every call that may
//! reach the HAL from the calling thread (manual measurements, calibration)
//! and every lifecycle call runs on a short-lived plain thread instead.

use std::sync::Arc;

use chibio_api::control::{
    CalibrateOd, ControlError, ControlResult, ExperimentRef, History, HistoryQuery, MeasureRequest,
    MeasureResult, OdCalibration, PingInfo, ReactorControl, ReactorStatus, RecordPage, RecordQuery,
    RunConfig,
};
use chibio_api::vars::{Value, VarName, VarSnapshot};

use super::Coordinator;

/// Serves the coordinator over RPC. RPC handlers run on tokio's blocking
/// pool, where the blocking HAL client must not be used (it would block a
/// runtime context); calls that reach the HAL from the API thread run on a
/// plain thread instead.
pub struct Served(pub Arc<Coordinator>);

impl Served {
    fn off_runtime<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Coordinator) -> ControlResult<T> + Send + 'static,
    ) -> ControlResult<T> {
        let c = self.0.clone();
        std::thread::Builder::new()
            .name("api-hal".into())
            .spawn(move || f(&c))
            .map_err(|e| ControlError::Internal {
                message: format!("spawning a thread: {e}"),
            })?
            .join()
            .unwrap_or_else(|_| {
                Err(ControlError::Internal {
                    message: "panic in a HAL call".into(),
                })
            })
    }
}

impl ReactorControl for Served {
    fn ping(&self) -> ControlResult<PingInfo> {
        self.0.ping()
    }
    fn status(&self) -> ControlResult<ReactorStatus> {
        self.0.status()
    }
    fn variables(&self) -> ControlResult<VarSnapshot> {
        self.0.variables()
    }
    fn set_variable(&self, name: &VarName, value: Value) -> ControlResult<Value> {
        self.0.set_variable(name, value)
    }
    fn release_manual(&self, resource: &str) -> ControlResult<()> {
        self.0.release_manual(resource)
    }
    fn script_state(
        &self,
        script: &str,
    ) -> ControlResult<serde_json::Map<String, serde_json::Value>> {
        self.0.script_state(script)
    }
    fn configure(&self, config: RunConfig) -> ControlResult<()> {
        self.0.configure(config)
    }
    fn start(&self) -> ControlResult<()> {
        self.off_runtime(|c| c.start())
    }
    fn stop(&self) -> ControlResult<()> {
        self.off_runtime(|c| c.stop())
    }
    fn history(&self, query: HistoryQuery) -> ControlResult<History> {
        self.0.history(query)
    }
    fn records(&self, query: RecordQuery) -> ControlResult<RecordPage> {
        self.0.records(query)
    }
    fn measure(&self, request: MeasureRequest) -> ControlResult<MeasureResult> {
        self.off_runtime(move |c| c.measure(request))
    }
    fn calibrate_od(&self, request: CalibrateOd) -> ControlResult<OdCalibration> {
        self.off_runtime(move |c| c.calibrate_od(request))
    }
    fn join_experiment(&self, experiment: ExperimentRef) -> ControlResult<()> {
        self.off_runtime(move |c| c.join_experiment(experiment))
    }
    fn leave_experiment(&self) -> ControlResult<()> {
        self.off_runtime(|c| c.leave_experiment())
    }
}
