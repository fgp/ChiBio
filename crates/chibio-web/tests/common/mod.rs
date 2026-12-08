//! Test support: fake supervisor and reactor processes served over real
//! chibio-rpc sockets, and helpers to call the web router in-process.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use chibio_api::EpochMs;
use chibio_api::control::*;
use chibio_api::data::{ExperimentFile, HistoryPoint, Record, RecordBody};
use chibio_api::hal::*;
use chibio_api::ids::*;
use chibio_api::safety::SafetyConfig;
use chibio_api::time::{ClockTrust, TimeSource, TimeStatus};
use chibio_api::vars::*;
use chibio_rpc::runtime::global_handle;
use chibio_rpc::server::{serve_reactor, serve_supervisor};
use chibio_rpc::sock;
use serde_json::{Value as Json, json};
use tower::ServiceExt;

pub fn dev(s: &str) -> DeviceId {
    DeviceId::new(s).unwrap()
}
pub fn vn(s: &str) -> VarName {
    VarName::new(s).unwrap()
}

/// Reactor on slot M0 / M2 of the fake stack.
pub const A: &str = "49163623021729157794";
pub const B: &str = "12296622731729157794";

// ---------------------------------------------------------------------------
// Fake reactor
// ---------------------------------------------------------------------------

pub struct ReactorState_ {
    pub vars: Vec<VarEntry>,
    pub run_state: RunState,
    pub experiment: Option<ExperimentRef>,
    pub alerts: Vec<String>,
    pub scripts: Vec<ScriptStatus>,
    pub heater_lock: Option<chibio_api::safety::HeaterLock>,
    pub log: Vec<String>,
    pub last_history: Option<HistoryQuery>,
    pub last_records: Option<RecordQuery>,
    pub configured: Option<RunConfig>,
    pub delay: Duration,
    pub history: Vec<HistoryPoint>,
}

pub struct FakeReactor {
    pub id: DeviceId,
    pub slot: Slot,
    pub st: Mutex<ReactorState_>,
}

fn meta(name: &str, kind: VarKind, ty: VarType, owner: Owner, writable: bool, default: Value) -> VarMeta {
    VarMeta {
        name: vn(name),
        kind,
        ty,
        unit: None,
        min: None,
        max: None,
        default,
        writable,
        record: true,
        persist: true,
        role: None,
        owner,
        description: None,
    }
}

fn entry(name: &str, kind: VarKind, owner: Owner, writable: bool, value: Value) -> VarEntry {
    let ty = value.var_type();
    VarEntry { meta: meta(name, kind, ty, owner, writable, value.clone()), value, updated: None }
}

fn fvars() -> Vec<VarEntry> {
    use VarKind::*;
    let script = |s: &str| Owner::Script(s.into());
    let mut v = vec![
        entry("heater.duty", Raw, script("thermostat"), false, Value::Float(0.0)),
        entry("stir.level", Raw, script("cycle"), false, Value::Float(0.0)),
        entry("pump1.rate", Raw, script("cycle"), false, Value::Float(0.0)),
        entry("pump2.rate", Raw, script("cycle"), false, Value::Float(0.0)),
        entry("pump3.rate", Raw, Owner::None, true, Value::Float(0.0)),
        entry("pump4.rate", Raw, Owner::None, true, Value::Float(0.0)),
        entry("uv.level", Raw, Owner::None, true, Value::Float(0.0)),
        entry("laser.level", Raw, Owner::None, true, Value::Float(0.0)),
        entry("led_v.level", Raw, Owner::None, true, Value::Float(0.0)),
        entry("led_v.scale", RawConfig, Owner::None, true, Value::Float(0.4)),
        entry("temp.internal", Sensor, Owner::Runtime, false, Value::Float(30.5)),
        entry("temp.external", Sensor, Owner::Runtime, false, Value::Float(21.0)),
        entry("temp.ir", Sensor, Owner::Runtime, false, Value::Float(36.25)),
        entry("od.zero", Calibration, Owner::None, true, Value::Float(65000.0)),
        entry("od.raw", Sensor, Owner::Runtime, false, Value::Float(42000.0)),
        entry("od.cal_a", Calibration, Owner::None, true, Value::Float(0.226)),
        entry("od.cal_b", Calibration, Owner::None, true, Value::Float(1.833)),
        entry("device.slot", Info, Owner::Runtime, false, Value::String("M0".into())),
        entry("thermostat.target", Exported, script("thermostat"), true, Value::Float(37.0)),
        entry("thermostat.enabled", Exported, script("thermostat"), true, Value::Bool(true)),
        entry("cycle.od", Exported, script("cycle"), false, Value::Float(0.512)),
        entry("cycle.od_target", Exported, script("cycle"), true, Value::Float(0.5)),
        entry("cycle.mode", Option, script("cycle"), true, Value::String("turbidostat".into())),
        entry("cycle.volume_ml", Option, script("cycle"), true, Value::Float(20.0)),
        entry("cycle.zigzag", Option, script("cycle"), true, Value::Bool(false)),
    ];
    for l in 'a'..='i' {
        v.push(entry(&format!("led_{l}.level"), Raw, Owner::None, true, Value::Float(0.0)));
    }
    v
}

impl FakeReactor {
    pub fn new(id: &str, slot: Slot) -> Arc<Self> {
        let scripts = vec![
            ScriptStatus {
                name: "thermostat".into(),
                state: ScriptState::Idle,
                sha256: "ab".into(),
                owns: vec!["heater".into()],
                exports: vec![vn("thermostat.target")],
                options: vec![],
                timers: vec![],
                last_run: None,
                consecutive_failures: 0,
                last_error: None,
            },
            ScriptStatus {
                name: "cycle".into(),
                state: ScriptState::Idle,
                sha256: "cd".into(),
                owns: vec!["stir".into(), "pump1".into(), "pump2".into()],
                exports: vec![vn("cycle.od")],
                options: vec![vn("cycle.mode")],
                timers: vec![],
                last_run: None,
                consecutive_failures: 0,
                last_error: None,
            },
        ];
        let history = (0..3)
            .map(|i| HistoryPoint {
                t_exp: 60.0 * i as f64,
                t_wall: EpochMs(1_796_743_800_000 + 60_000 * i),
                t_tentative: false,
                segment: 0,
                values: BTreeMap::from([
                    ("cycle.od".to_string(), 0.1 * (i + 1) as f64),
                    ("temp.ir".to_string(), 36.0 + i as f64 * 0.1),
                ]),
            })
            .collect();
        Arc::new(FakeReactor {
            id: dev(id),
            slot,
            st: Mutex::new(ReactorState_ {
                vars: fvars(),
                run_state: RunState::Idle { error: None },
                experiment: None,
                alerts: vec![],
                scripts,
                heater_lock: None,
                log: vec![],
                last_history: None,
                last_records: None,
                configured: None,
                delay: Duration::ZERO,
                history,
            }),
        })
    }

    pub fn value(&self, name: &str) -> Value {
        self.st.lock().unwrap().vars.iter().find(|e| e.meta.name.as_str() == name).unwrap().value.clone()
    }

    pub fn owner(&self, name: &str) -> Owner {
        self.st.lock().unwrap().vars.iter().find(|e| e.meta.name.as_str() == name).unwrap().meta.owner.clone()
    }

    pub fn log(&self) -> Vec<String> {
        self.st.lock().unwrap().log.clone()
    }

    pub fn set_value(&self, name: &str, v: Value, updated: i64) {
        let mut st = self.st.lock().unwrap();
        let e = st.vars.iter_mut().find(|e| e.meta.name.as_str() == name).unwrap();
        e.value = v;
        e.updated = Some(EpochMs(updated));
    }

    fn status_of(&self) -> ReactorStatus {
        let st = self.st.lock().unwrap();
        ReactorStatus {
            device_id: self.id.clone(),
            name: None,
            slot: Some(self.slot),
            hal_state: Some(ReactorState::Ready),
            led_version: Some(LedVersion::V2),
            boot_epoch: 1,
            heater_lock: st.heater_lock.clone(),
            run_state: st.run_state.clone(),
            experiment: st.experiment.clone(),
            joined: st.experiment.is_some(),
            run_config: st.configured.clone(),
            scripts: st.scripts.clone(),
            t_exp: None,
            segment: None,
            t_tentative: false,
            last_checkpoint: None,
            last_flushed_seq: 0,
            alerts: st.alerts.clone(),
        }
    }
}

fn busy(name: &str, owner: &Owner) -> ControlError {
    let ns = name.split('.').next().unwrap_or(name).to_string();
    ControlError::ResourceBusy { resource: ns, owner: owner.to_string() }
}

impl ReactorControl for FakeReactor {
    fn ping(&self) -> ControlResult<PingInfo> {
        Ok(PingInfo { device_id: Some(self.id.clone()), pid: 1, version: "0.1.0".into(), uptime_s: 1.0 })
    }
    fn status(&self) -> ControlResult<ReactorStatus> {
        Ok(self.status_of())
    }
    fn variables(&self) -> ControlResult<VarSnapshot> {
        let d = self.st.lock().unwrap().delay;
        std::thread::sleep(d);
        let st = self.st.lock().unwrap();
        Ok(VarSnapshot { version: 1, taken_at: EpochMs(1_796_743_800_000), vars: st.vars.clone() })
    }
    fn set_variable(&self, name: &VarName, value: Value) -> ControlResult<Value> {
        let mut st = self.st.lock().unwrap();
        st.log.push(format!("set {name} {value:?}"));
        let e = st
            .vars
            .iter_mut()
            .find(|e| &e.meta.name == name)
            .ok_or_else(|| ControlError::UnknownVariable { name: name.to_string() })?;
        use VarKind::*;
        match e.meta.kind {
            Sensor | Info => {
                return Err(ControlError::ReadOnly { name: name.to_string(), reason: "sensor".into() });
            }
            Raw | RawConfig => {
                if let Owner::Script(_) = &e.meta.owner {
                    return Err(busy(name.as_str(), &e.meta.owner));
                }
            }
            Exported if !e.meta.writable => {
                return Err(ControlError::ReadOnly { name: name.to_string(), reason: "export".into() });
            }
            _ => {}
        }
        let stored = match (e.meta.ty, &value) {
            (VarType::Float, Value::Int(i)) => Value::Float(*i as f64),
            (t, v) if v.var_type() == t => value.clone(),
            (t, v) => {
                return Err(ControlError::TypeMismatch { name: name.to_string(), expected: t, got: v.var_type() });
            }
        };
        // Like the safety cap of the test profile.
        if name.as_str() == "thermostat.target" {
            if let Some(x) = stored.as_f64() {
                if x > 35.0 {
                    return Err(ControlError::OutOfRange {
                        name: name.to_string(),
                        value: x,
                        min: Some(0.0),
                        max: Some(35.0),
                    });
                }
            }
        }
        if matches!(e.meta.kind, Raw | RawConfig) {
            e.meta.owner = Owner::Manual;
        }
        e.value = stored.clone();
        e.updated = Some(EpochMs(1_796_743_900_000));
        Ok(stored)
    }
    fn release_manual(&self, resource: &str) -> ControlResult<()> {
        self.st.lock().unwrap().log.push(format!("release {resource}"));
        Ok(())
    }
    fn script_state(&self, script: &str) -> ControlResult<serde_json::Map<String, Json>> {
        if script == "cycle" {
            Ok(json!({"cycles": 3, "integral": 0.0}).as_object().unwrap().clone())
        } else {
            Err(ControlError::NotFound { what: format!("script {script}") })
        }
    }
    fn configure(&self, config: RunConfig) -> ControlResult<()> {
        self.st.lock().unwrap().configured = Some(config);
        Ok(())
    }
    fn start(&self) -> ControlResult<()> {
        let mut st = self.st.lock().unwrap();
        if st.experiment.is_none() {
            return Err(ControlError::NoExperiment);
        }
        st.run_state = RunState::Running;
        st.log.push("start".into());
        Ok(())
    }
    fn stop(&self) -> ControlResult<()> {
        let mut st = self.st.lock().unwrap();
        st.run_state = RunState::Idle { error: None };
        st.log.push("stop".into());
        Ok(())
    }
    fn history(&self, query: HistoryQuery) -> ControlResult<History> {
        let mut st = self.st.lock().unwrap();
        st.last_history = Some(query.clone());
        let points = st
            .history
            .iter()
            .filter(|p| query.since_t_exp.is_none_or(|s| p.t_exp > s))
            .cloned()
            .collect();
        Ok(History { points })
    }
    fn records(&self, query: RecordQuery) -> ControlResult<RecordPage> {
        let mut st = self.st.lock().unwrap();
        st.last_records = Some(query.clone());
        let rec = |seq: u64| Record {
            seq,
            body: RecordBody::Sample { values: BTreeMap::from([("cycle.od".to_string(), Value::Float(0.5))]) },
            source: "cycle".into(),
            slot: Some(self.slot),
            t_wall: EpochMs(1_796_743_800_000),
            t_exp: seq as f64,
            t_tentative: false,
            segment: 0,
        };
        let records: Vec<Record> = (query.after_seq + 1..=5).take(query.limit as usize).map(rec).collect();
        Ok(RecordPage { records, last_seq: 5 })
    }
    fn measure(&self, request: MeasureRequest) -> ControlResult<MeasureResult> {
        self.st.lock().unwrap().log.push(format!("measure {request:?}"));
        Ok(match request {
            MeasureRequest::Temperatures => MeasureResult::Temperatures {
                temperatures: Temperatures { internal: Some(31.0), external: Some(22.0), ir: Some(35.5), ir_glitch: false },
            },
            MeasureRequest::Spectrum { request } => MeasureResult::Spectrum {
                spectrum: Spectrum {
                    readings: request
                        .bands
                        .iter()
                        .enumerate()
                        .map(|(i, b)| BandReading { band: *b, counts: 100 * (i as u16 + 1) })
                        .collect(),
                    gain: request.gain,
                    steps: request.steps,
                    saturated: false,
                    slot: self.slot,
                    boot_epoch: 1,
                },
            },
            MeasureRequest::Od { .. } => MeasureResult::Od { od: 0.75, raw: 30000.0 },
            MeasureRequest::Fp { bands, .. } => MeasureResult::Fp {
                base: 1000.0,
                emit: bands.iter().skip(1).enumerate().map(|(i, _)| 0.25 * (i as f64 + 1.0)).collect(),
            },
        })
    }
    fn calibrate_od(&self, request: CalibrateOd) -> ControlResult<OdCalibration> {
        self.st.lock().unwrap().log.push(format!("calibrate {:?}", request));
        Ok(OdCalibration { raw: request.raw.unwrap_or(1.0), od_zero: 60000.0 })
    }
    fn join_experiment(&self, experiment: ExperimentRef) -> ControlResult<()> {
        self.st.lock().unwrap().experiment = Some(experiment);
        Ok(())
    }
    fn leave_experiment(&self) -> ControlResult<()> {
        let mut st = self.st.lock().unwrap();
        st.experiment = None;
        st.run_state = RunState::Idle { error: None };
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Fake supervisor
// ---------------------------------------------------------------------------

pub struct SupState {
    pub entries: Vec<ReactorEntry>,
    pub time: TimeStatus,
    pub experiment: Option<ExperimentInfo>,
    pub ended: Vec<ExperimentInfo>,
    pub names: BTreeMap<DeviceId, String>,
    pub log: Vec<String>,
    pub export_dir: PathBuf,
    pub export_files: Vec<String>,
    pub hal_up: bool,
}

pub struct FakeSupervisor {
    pub st: Mutex<SupState>,
    pub reactors: Vec<Arc<FakeReactor>>,
}

pub const NOW: i64 = 1_796_743_800_000; // 2026-12-08T15:30:00Z

impl FakeSupervisor {
    fn log(&self, s: String) {
        self.st.lock().unwrap().log.push(s);
    }
    pub fn calls(&self) -> Vec<String> {
        self.st.lock().unwrap().log.clone()
    }
    fn info(&self, name: &str, created: i64, path: &Path, ended: Option<i64>, current: bool) -> ExperimentInfo {
        let folder = format!("{}_{}", chibio_api::time::folder_timestamp(EpochMs(created)), name);
        ExperimentInfo {
            file: ExperimentFile {
                schema: 1,
                name: name.into(),
                folder: folder.clone(),
                created: EpochMs(created),
                created_clock: ClockTrust::UserConfirmed,
                devices: vec![],
                reactor_names: BTreeMap::new(),
                ended: ended.map(EpochMs),
            },
            path: path.join(&folder).to_string_lossy().into_owned(),
            current,
        }
    }
}

impl ControlService for FakeSupervisor {
    fn list_reactors(&self) -> ControlResult<Vec<ReactorEntry>> {
        let st = self.st.lock().unwrap();
        let mut v = st.entries.clone();
        for e in &mut v {
            e.name = st.names.get(&e.device_id).cloned();
        }
        Ok(v)
    }
    fn rescan(&self) -> ControlResult<ScanResult> {
        self.log("rescan".into());
        Ok(ScanResult { slots: vec![], devices: vec![], at: EpochMs(NOW) })
    }
    fn health(&self) -> ControlResult<SystemHealth> {
        let entries = self.list_reactors()?;
        let st = self.st.lock().unwrap();
        Ok(SystemHealth {
            hal_process: ProcessState::Running { pid: 10 },
            hal: st.hal_up.then(|| HalHealth {
                backend: BackendKind::Sim,
                version: "0.1.0".into(),
                started_at: EpochMs(NOW),
                uptime: Duration::from_secs(10),
                safety: SafetyConfig::default(),
                healthy: true,
                bus: BusHealth::ok(),
                watchdog: WatchdogStatus { enabled: false, kicking: false, kicks: 0, stopped_reason: None },
                slots: vec![],
                executors: vec![],
            }),
            reactors: entries,
            time: st.time.clone(),
            experiment: st.experiment.clone(),
            supervisor_uptime_s: 5.0,
            version: "0.1.0".into(),
        })
    }
    fn restart_reactor(&self, device: &DeviceId) -> ControlResult<()> {
        self.log(format!("restart {device}"));
        Ok(())
    }
    fn time_status(&self) -> ControlResult<TimeStatus> {
        Ok(self.st.lock().unwrap().time.clone())
    }
    fn confirm_time(&self, now: EpochMs) -> ControlResult<TimeStatus> {
        let mut st = self.st.lock().unwrap();
        st.log.push(format!("confirm_time {}", now.0));
        if now.0 < 1_600_000_000_000 {
            return Err(ControlError::InvalidArgument { message: "implausible time".into() });
        }
        st.time = TimeStatus {
            trust: ClockTrust::UserConfirmed,
            now,
            unconfirmed_since: None,
            newest_commit_wall: None,
            ntp_synchronized: false,
            last_confirmation: Some((now, TimeSource::User)),
        };
        Ok(st.time.clone())
    }
    fn set_reactor_name(&self, device: &DeviceId, name: Option<String>) -> ControlResult<()> {
        let mut st = self.st.lock().unwrap();
        if st.experiment.is_none() {
            return Err(ControlError::NoExperiment);
        }
        match name {
            Some(n) => st.names.insert(device.clone(), n),
            None => st.names.remove(device),
        };
        Ok(())
    }
    fn create_experiment(&self, request: CreateExperiment) -> ControlResult<ExperimentInfo> {
        let mut st = self.st.lock().unwrap();
        st.log.push(format!("create_experiment {:?} {:?}", request.name, request.confirm_time));
        if let Some(e) = &st.experiment {
            return Err(ControlError::ExperimentActive { folder: e.file.folder.clone() });
        }
        if st.time.trust == ClockTrust::Unconfirmed {
            match request.confirm_time {
                None => return Err(ControlError::ClockUnconfirmed),
                Some(t) => {
                    st.time = TimeStatus {
                        trust: ClockTrust::UserConfirmed,
                        now: t,
                        unconfirmed_since: None,
                        newest_commit_wall: None,
                        ntp_synchronized: false,
                        last_confirmation: Some((t, TimeSource::User)),
                    }
                }
            }
        }
        let created = st.time.now.0;
        let dir = st.export_dir.clone();
        drop(st);
        let info = self.info(&request.name, created, &dir, None, true);
        for r in &self.reactors {
            r.join_experiment(ExperimentRef {
                folder: info.file.folder.clone(),
                path: info.path.clone(),
                name: info.file.name.clone(),
            })?;
        }
        self.st.lock().unwrap().experiment = Some(info.clone());
        Ok(info)
    }
    fn current_experiment(&self) -> ControlResult<Option<ExperimentInfo>> {
        Ok(self.st.lock().unwrap().experiment.clone())
    }
    fn list_experiments(&self) -> ControlResult<Vec<ExperimentInfo>> {
        let st = self.st.lock().unwrap();
        let mut v: Vec<ExperimentInfo> = st.experiment.iter().cloned().collect();
        v.extend(st.ended.iter().cloned());
        Ok(v)
    }
    fn end_experiment(&self) -> ControlResult<ExperimentInfo> {
        let cur = self.st.lock().unwrap().experiment.clone().ok_or(ControlError::NoExperiment)?;
        for r in &self.reactors {
            r.leave_experiment()?;
        }
        let mut st = self.st.lock().unwrap();
        let mut done = cur;
        done.current = false;
        done.file.ended = Some(EpochMs(NOW + 1000));
        st.experiment = None;
        st.ended.push(done.clone());
        Ok(done)
    }
    fn export_csv(&self, request: ExportRequest) -> ControlResult<ExportResult> {
        let st = self.st.lock().unwrap();
        let folder = request
            .experiment
            .clone()
            .or_else(|| st.experiment.as_ref().map(|e| e.file.folder.clone()))
            .ok_or(ControlError::NoExperiment)?;
        let dir = st.export_dir.join(&folder).join("export");
        std::fs::create_dir_all(&dir).map_err(|e| ControlError::Io { message: e.to_string() })?;
        let ids: Vec<String> = match &request.devices {
            Some(d) => d.iter().map(|d| d.to_string()).collect(),
            None => st.export_files.clone(),
        };
        let mut files = vec![];
        for id in ids {
            let p = dir.join(format!("{id}.csv"));
            std::fs::write(&p, "exp_time,od_measured\n0,0.5\n60,0.6\n").map_err(|e| ControlError::Io { message: e.to_string() })?;
            files.push(p.to_string_lossy().into_owned());
        }
        Ok(ExportResult { rows: 2 * files.len() as u64, files })
    }
    fn reset_fault(&self, device: &DeviceId) -> ControlResult<()> {
        self.log(format!("reset_fault {device}"));
        Ok(())
    }
    fn reset_heater_lock(&self, device: &DeviceId) -> ControlResult<()> {
        self.log(format!("reset_heater_lock {device}"));
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// The stack
// ---------------------------------------------------------------------------

pub struct Stack {
    pub dir: tempfile::TempDir,
    pub app: Router,
    pub sup: Arc<FakeSupervisor>,
    pub a: Arc<FakeReactor>,
    pub b: Arc<FakeReactor>,
}

fn entry_for(r: &FakeReactor, socket: &Path) -> ReactorEntry {
    ReactorEntry {
        device_id: r.id.clone(),
        slot: Some(r.slot),
        name: None,
        hal_state: ReactorState::Ready,
        process: ProcessState::Running { pid: 100 },
        socket: socket.to_string_lossy().into_owned(),
        run_state: Some(RunState::Idle { error: None }),
    }
}

pub fn unconfirmed() -> TimeStatus {
    TimeStatus {
        trust: ClockTrust::Unconfirmed,
        now: EpochMs(946_684_800_000), // the device believes it is 2000-01-01
        unconfirmed_since: Some(EpochMs(946_684_000_000)),
        newest_commit_wall: None,
        ntp_synchronized: false,
        last_confirmation: None,
    }
}

pub fn synced() -> TimeStatus {
    TimeStatus {
        trust: ClockTrust::Synced,
        now: EpochMs(NOW),
        unconfirmed_since: None,
        newest_commit_wall: None,
        ntp_synchronized: true,
        last_confirmation: None,
    }
}

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

impl Stack {
    /// Two reactors (M0 and M2), a synced clock, no experiment.
    pub fn new() -> Stack {
        Stack::with_time(synced())
    }

    pub fn with_time(time: TimeStatus) -> Stack {
        let dir = tempfile::tempdir().unwrap();
        let h = global_handle();
        let a = FakeReactor::new(A, Slot::M0);
        let b = FakeReactor::new(B, Slot::M2);
        let mut entries = vec![];
        for r in [&a, &b] {
            let sock_path = dir.path().join(format!("reactor-{}.sock", r.id));
            let l = sock::bind(&sock_path).unwrap();
            let ctl: Arc<dyn ReactorControl> = r.clone();
            let handle = serve_reactor(&h, l, ctl).unwrap();
            std::mem::forget(handle);
            entries.push(entry_for(r, &sock_path));
        }
        let sup = Arc::new(FakeSupervisor {
            st: Mutex::new(SupState {
                entries,
                time,
                experiment: None,
                ended: vec![],
                names: BTreeMap::new(),
                log: vec![],
                export_dir: dir.path().join("experiments"),
                export_files: vec![A.to_string(), B.to_string()],
                hal_up: true,
            }),
            reactors: vec![a.clone(), b.clone()],
        });
        let sup_sock = dir.path().join("control.sock");
        let l = sock::bind(&sup_sock).unwrap();
        let ctl: Arc<dyn ControlService> = sup.clone();
        std::mem::forget(serve_supervisor(&h, l, ctl).unwrap());
        let state = chibio_web::AppState::new(&sup_sock, repo_root());
        Stack { app: chibio_web::router(state), dir, sup, a, b }
    }

    pub async fn call(&self, method: &str, uri: &str, body: Option<Json>) -> (StatusCode, Json) {
        let (s, bytes) = self.raw(method, uri, body).await;
        let v = if bytes.is_empty() { Json::Null } else { serde_json::from_slice(&bytes).unwrap_or(Json::Null) };
        (s, v)
    }

    pub async fn raw(&self, method: &str, uri: &str, body: Option<Json>) -> (StatusCode, Vec<u8>) {
        let (s, _, b) = self.raw_h(method, uri, body).await;
        (s, b)
    }

    pub async fn raw_h(
        &self,
        method: &str,
        uri: &str,
        body: Option<Json>,
    ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let mut req = Request::builder().method(method).uri(uri);
        let body = match body {
            Some(b) => {
                req = req.header("content-type", "application/json");
                Body::from(serde_json::to_vec(&b).unwrap())
            }
            None => Body::empty(),
        };
        let resp = self.app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap().to_vec();
        (status, headers, bytes)
    }

    pub async fn get(&self, uri: &str) -> (StatusCode, Json) {
        self.call("GET", uri, None).await
    }
    pub async fn post(&self, uri: &str, body: Option<Json>) -> (StatusCode, Json) {
        self.call("POST", uri, body).await
    }
    pub async fn put(&self, uri: &str, body: Json) -> (StatusCode, Json) {
        self.call("PUT", uri, Some(body)).await
    }
}
