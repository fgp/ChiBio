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
use chibio_api::data::{ExperimentFile, Record, RecordBody};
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

pub mod stdvars;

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
//
// Its variables are the **real** ones: the standard variables of the reactor
// process plus the declarations of the real `scripts/std/*.rhai`, loaded with
// the real script host (see `stdvars`). Like the real process it declares the
// script variables only when a run is first started (`start`), validates
// `configure` with the real host, fixes the configuration after the first
// start, and applies `initial_values` at that start.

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
    pub record_queries: Vec<RecordQuery>,
    pub configured: Option<RunConfig>,
    pub delay: Duration,
    /// `status` takes this long.
    pub status_delay: Duration,
    /// The scripts of the run were loaded (first start done).
    pub started_once: bool,
    /// `start` fails with `ClockUnconfirmed` (first start, untrusted clock).
    pub clock_unconfirmed: bool,
    /// Records 1..=`rec_last` exist (default 5).
    pub rec_last: u64,
    /// `VarSnapshot::version`; bumped by every write.
    pub var_version: u64,
    /// Calls of `status` / `variables` (for the stream's poll count).
    pub status_calls: u64,
    pub variables_calls: u64,
}

pub struct FakeReactor {
    pub id: DeviceId,
    pub slot: Slot,
    pub st: Mutex<ReactorState_>,
}

fn entry_of(m: VarMeta) -> VarEntry {
    let value = m.default.clone();
    VarEntry { meta: m, value, updated: None }
}

fn busy(name: &str, owner: &Owner) -> ControlError {
    let ns = name.split('.').nth(1).unwrap_or(name).to_string();
    ControlError::ResourceBusy { resource: ns, owner: owner.to_string() }
}

/// `set_variable` on a list of entries, with the real store's rules (read-only
/// kinds, ownership, type, range). `manual`: a `manual_set` of that session,
/// which takes free raw resources; without it raw variables are read-only.
fn set_in(vars: &mut [VarEntry], name: &VarName, value: Value, manual: Option<&ManualSession>) -> ControlResult<Value> {
    let e = vars
        .iter_mut()
        .find(|e| &e.meta.name == name)
        .ok_or_else(|| ControlError::UnknownVariable { name: name.to_string() })?;
    use VarKind::*;
    match e.meta.kind {
        Sensor | Info => return Err(ControlError::ReadOnly { name: name.to_string(), reason: "sensor".into() }),
        Raw | RawConfig => {
            let Some(m) = manual else {
                return Err(ControlError::ReadOnly { name: name.to_string(), reason: "raw: use manual_set".into() });
            };
            match &e.meta.owner {
                Owner::Script(_) => return Err(busy(name.as_str(), &e.meta.owner)),
                Owner::Manual(o) if o != m => return Err(busy(name.as_str(), &e.meta.owner)),
                _ => {}
            }
        }
        _ if manual.is_some() => {
            return Err(ControlError::InvalidArgument { message: format!("{name} is not raw: use set_variable") });
        }
        Output => {
            return Err(ControlError::ReadOnly { name: name.to_string(), reason: "output".into() });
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
    if let Some(x) = stored.as_f64() {
        let (min, max) = (e.meta.min, e.meta.max);
        if min.is_some_and(|m| x < m) || max.is_some_and(|m| x > m) {
            return Err(ControlError::OutOfRange { name: name.to_string(), value: x, min, max, unit: e.meta.unit.clone() });
        }
    }
    if let Some(m) = manual {
        e.meta.owner = Owner::Manual(m.clone());
    }
    e.value = stored.clone();
    e.updated = Some(EpochMs(1_796_743_900_000));
    Ok(stored)
}

fn script_statuses(config: &RunConfig, decls: &std::collections::BTreeMap<String, stdvars::Decl>) -> Vec<ScriptStatus> {
    config
        .scripts
        .iter()
        .map(|s| {
            let d = &decls[&s.name];
            ScriptStatus {
                name: s.name.clone(),
                state: ScriptState::Idle,
                sha256: "00".into(),
                owns: d.owns.clone(),
                exports: d.vars.iter().map(|m| m.name.clone()).collect(),
                timers: vec![],
                last_run: None,
                last_error: None,
            }
        })
        .collect()
}

impl FakeReactor {
    pub fn new(id: &str, slot: Slot) -> Arc<Self> {
        let r = Arc::new(FakeReactor {
            id: dev(id),
            slot,
            st: Mutex::new(ReactorState_ {
                vars: vec![],
                run_state: RunState::Idle { error: None },
                experiment: None,
                alerts: vec![],
                scripts: vec![],
                heater_lock: None,
                log: vec![],
                last_history: None,
                last_records: None,
                record_queries: vec![],
                configured: None,
                delay: Duration::ZERO,
                status_delay: Duration::ZERO,
                started_once: false,
                clock_unconfirmed: false,
                rec_last: 5,
                var_version: 1,
                status_calls: 0,
                variables_calls: 0,
            }),
        });
        // Most tests start from a reactor whose standard scripts are loaded
        // (as after a start); `unload` gives the state before the first start.
        r.load(&stdvars::config_of(&["thermostat", "chemostat", "od", "turbidostat"])).expect("standard scripts load");
        // Realistic sensor / calibration values.
        for (n, v) in [
            ("hw.temp.internal", 30.5),
            ("hw.temp.external", 21.0),
            ("hw.temp.ir", 36.25),
        ] {
            r.force(n, Value::Float(v));
        }
        r.force("od.value", Value::Float(0.512));
        r
    }

    /// Declares the variables of the scripts of `config` (the first start).
    pub fn load(&self, config: &RunConfig) -> ControlResult<()> {
        let metas = stdvars::metas(config)?;
        let decls = stdvars::validate(config)?;
        let mut st = self.st.lock().unwrap();
        st.vars = metas.into_iter().map(entry_of).collect();
        st.scripts = script_statuses(config, &decls);
        Ok(())
    }

    /// The state before the first start of a run: only the standard variables
    /// exist, the scripts are not loaded, the configuration can still change.
    pub fn unload(&self) {
        let mut st = self.st.lock().unwrap();
        st.vars = stdvars::standard().into_iter().map(entry_of).collect();
        st.scripts.clear();
        st.started_once = false;
        st.configured = None;
        drop(st);
        for (n, v) in [("hw.temp.internal", 30.5), ("hw.temp.external", 21.0), ("hw.temp.ir", 36.25)] {
            self.force(n, Value::Float(v));
        }
    }

    /// Sets a value without any check or timestamp.
    pub fn force(&self, name: &str, v: Value) {
        let mut st = self.st.lock().unwrap();
        st.var_version += 1;
        st.vars.iter_mut().find(|e| e.meta.name.as_str() == name).unwrap_or_else(|| panic!("no {name}")).value = v;
    }

    pub fn has(&self, name: &str) -> bool {
        self.st.lock().unwrap().vars.iter().any(|e| e.meta.name.as_str() == name)
    }

    pub fn value(&self, name: &str) -> Value {
        self.st.lock().unwrap().vars.iter().find(|e| e.meta.name.as_str() == name).unwrap_or_else(|| panic!("no {name}")).value.clone()
    }

    pub fn owner(&self, name: &str) -> Owner {
        self.st.lock().unwrap().vars.iter().find(|e| e.meta.name.as_str() == name).unwrap().meta.owner.clone()
    }

    pub fn log(&self) -> Vec<String> {
        self.st.lock().unwrap().log.clone()
    }

    pub fn configured(&self) -> Option<RunConfig> {
        self.st.lock().unwrap().configured.clone()
    }

    pub fn set_value(&self, name: &str, v: Value, updated: i64) {
        let mut st = self.st.lock().unwrap();
        st.var_version += 1;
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
            joined: st.started_once,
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

impl ReactorControl for FakeReactor {
    fn ping(&self) -> ControlResult<PingInfo> {
        Ok(PingInfo { device_id: Some(self.id.clone()), pid: 1, version: "0.1.0".into(), uptime_s: 1.0 })
    }
    fn status(&self) -> ControlResult<ReactorStatus> {
        // The answer is read first, then delayed: a slow reply is stale.
        let d = {
            let mut st = self.st.lock().unwrap();
            st.status_calls += 1;
            st.status_delay
        };
        let st = self.status_of();
        std::thread::sleep(d);
        Ok(st)
    }
    fn variables(&self) -> ControlResult<VarSnapshot> {
        let d = self.st.lock().unwrap().delay;
        std::thread::sleep(d);
        let mut st = self.st.lock().unwrap();
        st.variables_calls += 1;
        Ok(VarSnapshot { version: st.var_version, taken_at: EpochMs(1_796_743_800_000), vars: st.vars.clone() })
    }
    fn set_variable(&self, name: &VarName, value: Value) -> ControlResult<Value> {
        let mut st = self.st.lock().unwrap();
        st.log.push(format!("set {name} {value:?}"));
        st.var_version += 1;
        set_in(&mut st.vars, name, value, None)
    }
    fn manual_set(&self, session: &ManualSession, name: &VarName, value: Value) -> ControlResult<Value> {
        let mut st = self.st.lock().unwrap();
        st.log.push(format!("manual_set {session} {name} {value:?}"));
        st.var_version += 1;
        set_in(&mut st.vars, name, value, Some(session))
    }
    fn release_manual(&self, session: &ManualSession, resource: &str) -> ControlResult<()> {
        let mut st = self.st.lock().unwrap();
        st.log.push(format!("release {session} {resource}"));
        let me = Owner::Manual(session.clone());
        for e in &mut st.vars {
            if e.meta.owner == me && e.meta.name.group() == Some(resource) {
                e.meta.owner = Owner::None;
            }
        }
        st.var_version += 1;
        Ok(())
    }
    fn manual_keepalive(&self, session: &ManualSession) -> ControlResult<Vec<String>> {
        let mut st = self.st.lock().unwrap();
        st.log.push(format!("keepalive {session}"));
        let me = Owner::Manual(session.clone());
        let mut held: Vec<String> =
            st.vars.iter().filter(|e| e.meta.owner == me).map(|e| e.meta.name.group().unwrap().to_string()).collect();
        held.dedup();
        Ok(held)
    }
    fn library(&self) -> ControlResult<Vec<LibraryScript>> {
        Ok(stdvars::STD_SCRIPTS
            .iter()
            .map(|(name, path)| {
                let d = &stdvars::all_decls()[*name];
                LibraryScript {
                    name: name.to_string(),
                    path: path.to_string(),
                    title: name.to_string(),
                    description: String::new(),
                    standard: true,
                    needs: if *name == "od" { vec!["chemostat".into(), "thermostat".into()] } else { vec![] },
                    owns: d.owns.clone(),
                    exports: d.vars.clone(),
                    error: None,
                }
            })
            .collect())
    }
    fn validate_config(&self, config: RunConfig) -> ControlResult<ConfigCheck> {
        self.st.lock().unwrap().log.push(format!("validate {}", config.scripts.len()));
        let mut check = ConfigCheck::default();
        let names: Vec<&str> = config.scripts.iter().map(|s| s.name.as_str()).collect();
        if names.contains(&"od") && !names.contains(&"chemostat") {
            check.errors.push(ConfigIssue { script: Some("od".into()), message: "od needs chemostat".into() });
        }
        if let Err(e) = stdvars::validate(&config) {
            check.errors.push(ConfigIssue { script: None, message: e.to_string() });
        }
        Ok(check)
    }
    fn script_state(&self, script: &str) -> ControlResult<serde_json::Map<String, Json>> {
        if script == "thermostat" {
            Ok(json!({"integral": 0.5}).as_object().unwrap().clone())
        } else {
            Err(ControlError::NotFound { what: format!("script {script}") })
        }
    }
    fn join(&self, config: RunConfig) -> ControlResult<()> {
        {
            let st = self.st.lock().unwrap();
            if st.experiment.is_none() {
                return Err(ControlError::NoExperiment);
            }
            if st.started_once {
                return Err(ControlError::InvalidState { message: "already joined".into() });
            }
            if st.clock_unconfirmed {
                return Err(ControlError::ClockUnconfirmed);
            }
        }
        let names: Vec<String> = config.scripts.iter().map(|s| s.name.clone()).collect();
        if names.iter().any(|n| n == "od") && !names.iter().any(|n| n == "chemostat") {
            return Err(ControlError::InvalidArgument { message: "od needs chemostat".into() });
        }
        self.load(&config)?; // the real script host
        let mut st = self.st.lock().unwrap();
        for sc in &mut st.scripts {
            sc.state = ScriptState::Inactive;
        }
        st.started_once = true;
        st.configured = Some(config);
        st.run_state = RunState::Joined;
        st.log.push(format!("join {}", names.join("+")));
        Ok(())
    }
    fn activate_script(&self, name: &str) -> ControlResult<()> {
        let mut st = self.st.lock().unwrap();
        if !st.started_once {
            return Err(ControlError::InvalidState { message: "not joined".into() });
        }
        let owns = st.scripts.iter().find(|s| s.name == name).ok_or_else(|| ControlError::NotFound { what: format!("script {name}") })?.owns.clone();
        for ns in &owns {
            let busy = st.vars.iter().find(|e| e.meta.name.as_str().starts_with(&format!("{ns}.")) && matches!(&e.meta.owner, Owner::Script(o) if o != name));
            if let Some(e) = busy {
                return Err(ControlError::ResourceBusy { resource: ns.clone(), owner: e.meta.owner.to_string() });
            }
        }
        for e in &mut st.vars {
            if owns.iter().any(|ns| e.meta.name.as_str().starts_with(&format!("{ns}."))) && matches!(e.meta.kind, VarKind::Raw | VarKind::RawConfig) {
                e.meta.owner = Owner::Script(name.to_string());
            }
        }
        st.scripts.iter_mut().find(|s| s.name == name).unwrap().state = ScriptState::Idle;
        st.var_version += 1;
        st.log.push(format!("activate {name}"));
        Ok(())
    }
    fn deactivate_script(&self, name: &str) -> ControlResult<()> {
        let mut st = self.st.lock().unwrap();
        let sc = st.scripts.iter_mut().find(|s| s.name == name).ok_or_else(|| ControlError::NotFound { what: format!("script {name}") })?;
        sc.state = ScriptState::Inactive;
        let me = Owner::Script(name.to_string());
        for e in &mut st.vars {
            if e.meta.owner == me {
                e.meta.owner = Owner::None;
            }
        }
        st.var_version += 1;
        st.log.push(format!("deactivate {name}"));
        Ok(())
    }
    fn deactivate_all(&self) -> ControlResult<()> {
        let names: Vec<String> = self.st.lock().unwrap().scripts.iter().map(|s| s.name.clone()).collect();
        for n in names {
            self.deactivate_script(&n)?;
        }
        self.st.lock().unwrap().log.push("all_off".into());
        Ok(())
    }
    fn history(&self, query: HistoryQuery) -> ControlResult<HistoryRange> {
        let mut st = self.st.lock().unwrap();
        st.last_history = Some(query.clone());
        Ok(fake_range(&query, st.rec_last))
    }
    fn variable_updates(&self, after_seq: u64, names: Vec<String>, limit: u32) -> ControlResult<VariableUpdates> {
        let st = self.st.lock().unwrap();
        let last = st.rec_last;
        let updates = (after_seq.saturating_add(1)..=last)
            .take(limit as usize)
            .map(|seq| VariableUpdate { seq, t_exp: seq as f64, t_tentative: false, name: "od.value".into(), value: Value::Float(0.5) })
            .filter(|u| names.is_empty() || names.contains(&u.name))
            .collect();
        // As the reactor: never below `after_seq`, so a new stream does not show here.
        Ok(VariableUpdates { updates, last_seq: last.max(after_seq), truncated: false })
    }
    fn records(&self, query: RecordQuery) -> ControlResult<RecordPage> {
        let mut st = self.st.lock().unwrap();
        st.last_records = Some(query.clone());
        st.record_queries.push(query.clone());
        let rec = |seq: u64| Record {
            seq,
            body: RecordBody::Sample { values: BTreeMap::from([("od.value".to_string(), Value::Float(0.5))]) },
            source: "od".into(),
            slot: Some(self.slot),
            t_wall: EpochMs(1_796_743_800_000),
            t_exp: seq as f64,
            t_tentative: false,
            segment: 0,
        };
        let last = st.rec_last;
        let records: Vec<Record> = (query.after_seq.saturating_add(1)..=last).take(query.limit as usize).map(rec).collect();
        Ok(RecordPage { records, last_seq: last })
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
            MeasureRequest::Od { .. } => MeasureResult::Od { raw: 30000.0 },
            MeasureRequest::Fp { bands, .. } => MeasureResult::Fp {
                counts: (1..=bands.len()).map(|i| 1000.0 / i as f64).collect(),
            },
        })
    }
    fn join_experiment(&self, experiment: ExperimentRef) -> ControlResult<()> {
        self.st.lock().unwrap().experiment = Some(experiment);
        Ok(())
    }
    fn leave_experiment(&self) -> ControlResult<()> {
        let mut st = self.st.lock().unwrap();
        st.experiment = None;
        st.run_state = RunState::Idle { error: None };
        // The next experiment configures and loads its scripts afresh.
        st.started_once = false;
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
    /// The last experiment_history call.
    pub last_history: Option<(Option<String>, DeviceId, HistoryQuery)>,
}

/// A history of `od.value` = 0.5 at t_exp 1..=last (one bucket per second).
pub fn fake_range(q: &HistoryQuery, last: u64) -> HistoryRange {
    let series = q
        .names
        .iter()
        .map(|n| RangeSeries {
            name: n.clone(),
            points: if n == "od.value" {
                (1..=last)
                    .map(|i| RangePoint { t_exp: i as f64, min: 0.5, max: 0.5, mean: 0.5, n: 1, tentative: false, unresolved: false })
                    .collect()
            } else {
                vec![]
            },
        })
        .collect();
    HistoryRange { from_t_exp: q.from_t_exp.unwrap_or(0.0), to_t_exp: q.to_t_exp.unwrap_or(last as f64), bucket_s: 1.0, series, last_seq: last }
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
                name: name.into(),
                folder: folder.clone(),
                created: EpochMs(created),
                created_clock: ClockTrust::UserConfirmed,
                devices: vec![],
                reactor_names: BTreeMap::new(),
                ended: ended.map(EpochMs),
                notes: String::new(),
                default_config: None,
            },
            db_path: path.join(&folder).join("experiment.db").to_string_lossy().into_owned(),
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
        let mut info = self.info(&request.name, created, &dir, None, true);
        info.file.default_config = request.default_config;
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
    fn delete_experiment(&self, experiment: String) -> ControlResult<()> {
        let mut st = self.st.lock().unwrap();
        if st.experiment.as_ref().is_some_and(|e| e.file.folder == experiment) {
            return Err(ControlError::InvalidState { message: "current".into() });
        }
        let n = st.ended.len();
        st.ended.retain(|e| e.file.folder != experiment);
        if st.ended.len() == n { Err(ControlError::NotFound { what: experiment }) } else { Ok(()) }
    }
    fn experiment_state(&self, experiment: Option<String>) -> ControlResult<ExperimentState> {
        let st = self.st.lock().unwrap();
        let experiment = match &experiment {
            None => st.experiment.clone().ok_or(ControlError::NoExperiment)?,
            Some(f) => st.experiment.iter().chain(&st.ended).find(|e| &e.file.folder == f).cloned().ok_or_else(|| {
                ControlError::NotFound { what: format!("experiment {f}") }
            })?,
        };
        Ok(ExperimentState { experiment, reactors: vec![] })
    }
    fn experiment_history(&self, experiment: Option<String>, device: &DeviceId, query: HistoryQuery) -> ControlResult<HistoryRange> {
        let mut st = self.st.lock().unwrap();
        st.last_history = Some((experiment.clone(), device.clone(), query.clone()));
        if query.from_t_exp.zip(query.to_t_exp).is_some_and(|(a, b)| a > b) {
            return Err(ControlError::InvalidArgument { message: "from_t_exp after to_t_exp".into() });
        }
        if experiment.as_deref().is_some_and(|f| f.is_empty() || f.contains(['/', '\\']) || f.starts_with('.')) {
            return Err(ControlError::InvalidArgument { message: "experiment: a folder name".into() });
        }
        match &experiment {
            None if st.experiment.is_none() => return Err(ControlError::NoExperiment),
            Some(f) if st.experiment.as_ref().is_none_or(|e| &e.file.folder != f) && !st.ended.iter().any(|e| &e.file.folder == f) => {
                return Err(ControlError::NotFound { what: format!("experiment {f}") });
            }
            _ => {}
        }
        let last = self.reactors.iter().find(|r| &r.id == device).map_or(0, |r| r.st.lock().unwrap().rec_last);
        Ok(fake_range(&query, last))
    }
    fn set_experiment_notes(&self, experiment: Option<String>, notes: String) -> ControlResult<ExperimentInfo> {
        if notes.len() > 64 * 1024 {
            return Err(ControlError::InvalidArgument { message: "notes longer than 64 KiB".into() });
        }
        let mut st = self.st.lock().unwrap();
        let st = &mut *st;
        let e = match &experiment {
            None => st.experiment.as_mut().ok_or(ControlError::NoExperiment)?,
            Some(f) => st
                .experiment
                .iter_mut()
                .chain(st.ended.iter_mut())
                .find(|e| &e.file.folder == f)
                .ok_or_else(|| ControlError::NotFound { what: format!("experiment {f}") })?,
        };
        e.file.notes = notes;
        Ok(e.clone())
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
    pub state: Arc<chibio_web::AppState>,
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
                last_history: None,
            }),
            reactors: vec![a.clone(), b.clone()],
        });
        let sup_sock = dir.path().join("control.sock");
        let l = sock::bind(&sup_sock).unwrap();
        let ctl: Arc<dyn ControlService> = sup.clone();
        std::mem::forget(serve_supervisor(&h, l, ctl).unwrap());
        // A fast live stream for the tests.
        let state = chibio_web::AppState::with_poll_interval(&sup_sock, Duration::from_millis(100));
        Stack { app: chibio_web::router(state.clone()), state, dir, sup, a, b }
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

// ---------------------------------------------------------------------------
// Server-Sent Events client
// ---------------------------------------------------------------------------

pub struct Sse {
    body: std::pin::Pin<Box<dyn futures::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Send>>,
    buf: String,
    /// This connection's manual-control session (its first event).
    pub session: String,
}

impl Sse {
    /// Opens `uri` as an event stream and reads its `session` event.
    pub async fn open(s: &Stack, uri: &str) -> Sse {
        let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let resp = s.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()["content-type"], "text/event-stream");
        let mut c = Sse { body: Box::pin(resp.into_body().into_data_stream()), buf: String::new(), session: String::new() };
        let (ev, d) = c.next(Duration::from_secs(3)).await;
        assert_eq!(ev, "session", "{d}");
        c.session = d["session"].as_str().unwrap().to_string();
        c
    }

    /// The next event (`event`, parsed `data`), skipping keep-alive comments;
    /// panics after `wait`.
    pub async fn next(&mut self, wait: Duration) -> (String, Json) {
        use futures::StreamExt;
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            if let Some(i) = self.buf.find("\n\n") {
                let block: String = self.buf.drain(..i + 2).collect();
                let (mut ev, mut data) = (String::from("message"), String::new());
                for line in block.lines() {
                    if let Some(v) = line.strip_prefix("event:") {
                        ev = v.trim().to_string();
                    } else if let Some(v) = line.strip_prefix("data:") {
                        data.push_str(v.strip_prefix(' ').unwrap_or(v));
                    }
                }
                if data.is_empty() {
                    continue; // comment / keep-alive
                }
                return (ev, serde_json::from_str(&data).unwrap());
            }
            let chunk = tokio::time::timeout_at(deadline, self.body.next())
                .await
                .expect("no event in time")
                .expect("stream ended")
                .unwrap();
            self.buf.push_str(std::str::from_utf8(&chunk).unwrap());
        }
    }

    /// The next event named `name` (others are skipped).
    pub async fn next_named(&mut self, name: &str, wait: Duration) -> Json {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let (ev, d) = self.next(left).await;
            if ev == name {
                return d;
            }
        }
    }
}
