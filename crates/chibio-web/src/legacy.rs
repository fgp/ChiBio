//! The best-effort legacy UI adapter (REFACTORING.md §5.6, docs/UI-ADAPTER.md).
//!
//! Serves `templates/index.html` and `static/`, and reimplements the legacy
//! Flask routes (ARCH §4) on top of the supervisor and the reactors'
//! `ReactorControl`. Which variable each legacy item maps to is decided in
//! [`crate::legacy_map`] only.
//!
//! State kept in this process (as in the legacy code, everything else lives in
//! the reactors): the selected `UIDevice` (a slot), a per-device status
//! terminal, remembered "targets" of switched-off outputs, the legacy
//! fluorescence settings and the last manual measurements.
//!
//! Success is `204 No Content`, as in the legacy code; failures are JSON
//! errors ([`crate::error`]) that the UI additions (`static/chibio-ui.js`)
//! turn into toasts, e.g. "heater is controlled by thermostat".

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use axum::Json as AxJson;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use chibio_api::EpochMs;
use chibio_api::RAW_RESOURCES;
use chibio_api::control::*;
use chibio_api::hal::{ReactorState, SpectrumRequest};
use chibio_api::ids::{Band, DeviceId, Output, Slot};
use chibio_api::time::{ClockTrust, folder_timestamp};
use chibio_api::vars::{VarName, VarSnapshot, Value};
use serde_json::{Map, Value as Json, json};

use crate::AppState;
use crate::backend::Reactor;
use crate::error::{ApiError, ApiResult};
use crate::legacy_map::{self as map, Item, OnSpec};

// ---------------------------------------------------------------------------
// Process-local UI state
// ---------------------------------------------------------------------------

const TERMINAL_LINES: usize = 200;

/// The legacy fluorescence-protein measurement settings (`FP1`…`FP3`).
#[derive(Clone, Debug)]
pub struct Fp {
    pub on: bool,
    pub led: String,
    pub base: String,
    pub emit1: String,
    pub emit2: String,
    pub gain: String,
}

/// `(time ms, internal, external, ir)` of a manual temperature measurement.
pub type Temps = (i64, Option<f64>, Option<f64>, Option<f64>);

/// Last manual measurements, shown until a variable is newer.
#[derive(Clone, Debug, Default)]
pub struct Cache {
    pub temps: Option<Temps>,
    /// `(time ms, od, raw)`.
    pub od: Option<(i64, f64, f64)>,
    pub spectrum: Option<BTreeMap<String, f64>>,
    /// `(base, emit1, emit2)` per FP.
    pub fp: [Option<(f64, f64, f64)>; 3],
}

/// Everything the adapter remembers per device.
#[derive(Clone, Debug)]
pub struct DeviceUi {
    pub terminal: VecDeque<String>,
    pub hidden_alerts: HashSet<String>,
    /// Remembered targets of outputs that are off (`SetOutputTarget`).
    pub targets: HashMap<String, f64>,
    pub fp: [Fp; 3],
    pub light_excite: String,
    pub cache: Cache,
}

impl Default for DeviceUi {
    fn default() -> Self {
        let fp = |led: &str, e1: &str, e2: &str| Fp {
            on: false,
            led: led.into(),
            base: "CLEAR".into(),
            emit1: e1.into(),
            emit2: e2.into(),
            gain: "x10".into(),
        };
        DeviceUi {
            terminal: VecDeque::new(),
            hidden_alerts: HashSet::new(),
            targets: HashMap::new(),
            fp: [fp("LEDB", "nm510", "nm550"), fp("LEDD", "nm583", "nm620"), fp("LEDE", "nm620", "nm670")],
            light_excite: "LEDD".into(),
            cache: Cache::default(),
        }
    }
}

struct Ui {
    slot: Slot,
    devices: HashMap<DeviceId, DeviceUi>,
}

/// The adapter's process-local state.
pub struct LegacyState {
    ui: Mutex<Ui>,
}

impl Default for LegacyState {
    fn default() -> Self {
        LegacyState { ui: Mutex::new(Ui { slot: Slot::M0, devices: HashMap::new() }) }
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `2026-12-08 15:30:00` (UTC, device clock).
pub fn fmt_time(ms: i64) -> String {
    let s = folder_timestamp(EpochMs(ms)); // YYYY-MM-DDTHH-MM-SS
    if s.len() < 19 {
        return s;
    }
    format!("{} {}:{}:{}", &s[..10], &s[11..13], &s[14..16], &s[17..19])
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

impl LegacyState {
    fn with<R>(&self, f: impl FnOnce(&mut Ui) -> R) -> R {
        f(&mut self.ui.lock().unwrap())
    }

    fn dev<R>(&self, id: &DeviceId, f: impl FnOnce(&mut DeviceUi) -> R) -> R {
        self.with(|u| f(u.devices.entry(id.clone()).or_default()))
    }

    /// The selected slot; moves to the first occupied slot if the selected one is empty.
    pub fn effective_slot(&self, entries: &[ReactorEntry]) -> Slot {
        self.with(|u| {
            let has = |s: Slot| entries.iter().any(|e| e.slot == Some(s));
            if !has(u.slot) {
                if let Some(s) = Slot::ALL.iter().copied().find(|s| has(*s)) {
                    u.slot = s;
                }
            }
            u.slot
        })
    }

    pub fn select(&self, slot: Slot) {
        self.with(|u| u.slot = slot);
    }

    /// Adds a line to the device's status terminal.
    pub fn log(&self, id: &DeviceId, msg: &str) {
        let line = format!("{}  - {}", fmt_time(now_ms()), escape(msg));
        self.dev(id, |d| {
            d.terminal.push_front(line);
            d.terminal.truncate(TERMINAL_LINES);
        });
    }

    pub fn snapshot(&self, id: &DeviceId) -> DeviceUi {
        self.dev(id, |d| d.clone())
    }

    fn target_of(&self, id: &DeviceId, it: &Item) -> f64 {
        self.dev(id, |d| d.targets.get(it.name).copied().unwrap_or(it.default))
    }
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

type S = State<Arc<AppState>>;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/", get(index))
        .route("/getSysdata/", get(get_sysdata))
        .route("/changeDevice/{m}", post(change_device))
        .route("/scanDevices/{which}", post(scan_devices))
        .route("/ClearTerminal/{m}", post(clear_terminal))
        .route("/SetFPMeasurement/{item}/{excite}/{base}/{emit1}/{emit2}/{gain}", post(set_fp))
        .route("/SetOutputTarget/{item}/{m}/{value}", post(set_output_target))
        .route("/SetOutputOn/{item}/{force}/{m}", post(set_output_on))
        .route("/Direction/{item}/{m}", post(direction))
        .route("/GetSpectrum/{gain}/{m}", post(get_spectrum))
        .route("/SetCustom/{program}/{status}", post(unsupported_custom))
        .route("/SetLightActuation/{excite}", post(unsupported_light))
        .route("/CharacteriseDevice/{m}/{program}", post(unsupported_characterise))
        .route("/CalibrateOD/{item}/{m}/{value}/{value2}", post(calibrate_od))
        .route("/MeasureOD/{m}", post(measure_od))
        .route("/MeasureFP/{m}", post(measure_fp))
        .route("/MeasureTemp/{which}/{m}", post(measure_temp))
        .route("/ExperimentReset", post(experiment_reset))
        .route("/Experiment/{value}/{m}", post(experiment))
}

async fn index(State(s): S) -> Response {
    let path = s.web_root.join("templates").join("index.html");
    match tokio::fs::read_to_string(&path).await {
        Ok(html) => ([(header::CACHE_CONTROL, "no-store")], Html(html)).into_response(),
        Err(e) => ApiError::not_found(format!("cannot read {}: {e}", path.display())).into_response(),
    }
}

// ---------------------------------------------------------------------------
// Resolving the target device
// ---------------------------------------------------------------------------

struct Target {
    entry: ReactorEntry,
    r: Reactor,
}

impl Target {
    fn id(&self) -> &DeviceId {
        &self.entry.device_id
    }
}

/// The device in the slot `m` (`"0"` = the UI device, `"M3"` = slot M3).
async fn target(s: &AppState, m: &str) -> ApiResult<Target> {
    let entries = s.backend.entries().await?;
    let slot = if m == "0" || m.is_empty() {
        s.legacy.effective_slot(&entries)
    } else {
        Slot::from_str(m).map_err(|e| ApiError::bad_request(e.to_string()))?
    };
    let entry = entries
        .into_iter()
        .find(|e| e.slot == Some(slot))
        .ok_or_else(|| ApiError::not_found(format!("no reactor in {slot}")))?;
    let r = s.backend.reactor_at(&entry.socket).await;
    Ok(Target { entry, r })
}

/// Logs a failure to the device's terminal; `204` on success.
fn done(s: &AppState, t: &Target, res: ApiResult<()>) -> ApiResult<StatusCode> {
    match res {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(e) => {
            s.legacy.log(t.id(), &format!("Error: {}", e.message()));
            Err(e)
        }
    }
}

async fn write(r: &Reactor, var: &str, v: Value) -> ApiResult<()> {
    let name = VarName::new(var).map_err(|e| ApiError::bad_request(e.to_string()))?;
    r.set_variable(name, v).await?;
    Ok(())
}

fn num(snap: &VarSnapshot, var: &str) -> Option<f64> {
    snap.get(var).and_then(Value::as_f64)
}

fn nonzero(snap: &VarSnapshot, var: &str) -> bool {
    num(snap, var).is_some_and(|x| x != 0.0)
}

// ---------------------------------------------------------------------------
// Simple routes
// ---------------------------------------------------------------------------

async fn change_device(State(s): S, Path(m): Path<String>) -> ApiResult<StatusCode> {
    let slot = Slot::from_str(&m).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let entries = s.backend.entries().await?;
    // As in the legacy code, selecting an empty slot is silently ignored.
    if entries.iter().any(|e| e.slot == Some(slot)) {
        s.legacy.select(slot);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn scan_devices(State(s): S, Path(_which): Path<String>) -> ApiResult<StatusCode> {
    s.backend.sup().await.rescan().await?;
    s.backend.forget_entries();
    Ok(StatusCode::NO_CONTENT)
}

async fn clear_terminal(State(s): S, Path(m): Path<String>) -> ApiResult<StatusCode> {
    let t = target(&s, &m).await?;
    let alerts = t.r.status().await.map(|st| st.alerts).unwrap_or_default();
    s.legacy.dev(t.id(), |d| {
        d.terminal.clear();
        d.hidden_alerts.extend(alerts);
    });
    s.legacy.log(t.id(), "Terminal Cleared");
    Ok(StatusCode::NO_CONTENT)
}

fn gain_of(s: &str) -> ApiResult<u8> {
    s.trim_start_matches('x').parse().map_err(|_| ApiError::bad_request(format!("bad gain {s:?}")))
}

// ---------------------------------------------------------------------------
// Outputs
// ---------------------------------------------------------------------------

fn lookup(item: &str) -> ApiResult<&'static Item> {
    map::item(item).ok_or_else(|| ApiError::not_found(format!("unknown item {item:?}")))
}

async fn set_output_target(State(s): S, Path((item, m, value)): Path<(String, String, String)>) -> ApiResult<StatusCode> {
    let it = lookup(&item)?;
    let value: f64 = value.parse().map_err(|_| ApiError::bad_request(format!("bad value {value:?}")))?;
    if !value.is_finite() {
        return Err(ApiError::bad_request("value must be finite"));
    }
    let value = value.clamp(it.min, it.max);
    let t = target(&s, &m).await?;
    let res = async {
        if it.var.is_empty() {
            return Err(ApiError::unsupported(format!("{} has no target value", it.name)));
        }
        s.legacy.dev(t.id(), |d| d.targets.insert(it.name.to_string(), value));
        match it.on {
            // A raw output: the target only reaches the hardware while it is on.
            OnSpec::NonZero => {
                let snap = t.r.variables().await?;
                if nonzero(&snap, it.var) { write(&t.r, it.var, Value::Float(value)).await } else { Ok(()) }
            }
            _ => write(&t.r, it.var, Value::Float(value)).await,
        }
    }
    .await;
    done(&s, &t, res)
}

async fn set_output_on(State(s): S, Path((item, force, m)): Path<(String, String, String)>) -> ApiResult<StatusCode> {
    let it = lookup(&item)?;
    let force: i32 = force.parse().map_err(|_| ApiError::bad_request(format!("bad force {force:?}")))?;
    let t = target(&s, &m).await?;
    let res = async {
        let snap = t.r.variables().await?;
        match it.on {
            OnSpec::NonZero => {
                let want = match force {
                    0 => false,
                    1 => true,
                    _ => !nonzero(&snap, it.var),
                };
                let level = if want { s.legacy.target_of(t.id(), it) } else { 0.0 };
                write(&t.r, it.var, Value::Float(level)).await
            }
            OnSpec::Var { var, on, off } => {
                let now_on = snap.get(var).is_some_and(|v| on.matches(v));
                let want = match force {
                    0 => false,
                    1 => true,
                    _ => !now_on,
                };
                write(&t.r, var, if want { on.value() } else { off.value() }).await
            }
            OnSpec::NoFlag => Err(ApiError::unsupported(format!("{} cannot be switched", it.name))),
        }
    }
    .await;
    done(&s, &t, res)
}

async fn direction(State(s): S, Path((item, m)): Path<(String, String)>) -> ApiResult<StatusCode> {
    let it = lookup(&item)?;
    if !it.signed {
        return Err(ApiError::bad_request(format!("{} has no direction", it.name)));
    }
    let t = target(&s, &m).await?;
    let res = async {
        let flipped = -s.legacy.target_of(t.id(), it);
        s.legacy.dev(t.id(), |d| d.targets.insert(it.name.to_string(), flipped));
        let snap = t.r.variables().await?;
        match num(&snap, it.var) {
            Some(cur) if cur != 0.0 => write(&t.r, it.var, Value::Float(-cur)).await,
            _ => Ok(()),
        }
    }
    .await;
    done(&s, &t, res)
}

// ---------------------------------------------------------------------------
// Fluorescence, measurements, calibration
// ---------------------------------------------------------------------------

async fn set_fp(
    State(s): S,
    Path((item, excite, base, emit1, emit2, gain)): Path<(String, String, String, String, String, String)>,
) -> ApiResult<StatusCode> {
    let n: usize = match item.as_str() {
        "FP1" => 1,
        "FP2" => 2,
        "FP3" => 3,
        _ => return Err(ApiError::not_found(format!("unknown item {item:?}"))),
    };
    let gain_n = gain_of(&gain)?;
    let t = target(&s, "0").await?;
    // As in the legacy code, the same call switches the measurement on and off.
    let on = s.legacy.dev(t.id(), |d| {
        let f = &mut d.fp[n - 1];
        f.on = !f.on;
        if f.on {
            f.led = excite.clone();
            f.base = base.clone();
            f.emit1 = emit1.clone();
            f.emit2 = emit2.clone();
            f.gain = gain.clone();
        }
        f.on
    });
    // Best effort: tell the cycle script, if it declares these options.
    let mut sets: Vec<(String, Value)> = vec![(map::fp_var(n, "on"), Value::Bool(on))];
    if on {
        sets.push((map::fp_var(n, "led"), Value::String(excite)));
        sets.push((map::fp_var(n, "base_band"), Value::String(base)));
        sets.push((map::fp_var(n, "emit1_band"), Value::String(emit1)));
        sets.push((map::fp_var(n, "emit2_band"), Value::String(emit2)));
        sets.push((map::fp_var(n, "gain"), Value::Int(gain_n as i64)));
    }
    for (var, v) in sets {
        if let Err(e) = write(&t.r, &var, v).await {
            tracing::debug!("legacy FP option {var} not set: {}", e.message());
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

fn parse_band(name: &str) -> ApiResult<Band> {
    serde_json::from_value(Json::String(name.to_string())).map_err(|_| ApiError::bad_request(format!("bad band {name:?}")))
}

async fn measure_fp(State(s): S, Path(m): Path<String>) -> ApiResult<StatusCode> {
    let t = target(&s, &m).await?;
    let res = async {
        let fps = s.legacy.snapshot(t.id()).fp;
        for (i, f) in fps.iter().enumerate().filter(|(_, f)| f.on) {
            let led = Output::from_str(&f.led).map_err(|e| ApiError::bad_request(e.to_string()))?;
            let mut bands = vec![parse_band(&f.base)?];
            let used: Vec<bool> = [&f.emit1, &f.emit2].iter().map(|b| b.as_str() != "OFF").collect();
            for (b, u) in [&f.emit1, &f.emit2].iter().zip(&used) {
                if *u {
                    bands.push(parse_band(b)?);
                }
            }
            let req = MeasureRequest::Fp { led, bands, gain: gain_of(&f.gain)? };
            if let MeasureResult::Fp { base, emit } = t.r.measure(req).await? {
                let mut it = emit.into_iter();
                let e1 = if used[0] { it.next().unwrap_or(0.0) } else { 0.0 };
                let e2 = if used[1] { it.next().unwrap_or(0.0) } else { 0.0 };
                s.legacy.dev(t.id(), |d| d.cache.fp[i] = Some((base, e1, e2)));
            }
        }
        Ok(())
    }
    .await;
    done(&s, &t, res)
}

async fn measure_temp(State(s): S, Path((_which, m)): Path<(String, String)>) -> ApiResult<StatusCode> {
    let t = target(&s, &m).await?;
    let res = async {
        if let MeasureResult::Temperatures { temperatures: x } = t.r.measure(MeasureRequest::Temperatures).await? {
            s.legacy.dev(t.id(), |d| d.cache.temps = Some((now_ms(), x.internal, x.external, x.ir)));
        }
        Ok(())
    }
    .await;
    done(&s, &t, res)
}

async fn measure_od(State(s): S, Path(m): Path<String>) -> ApiResult<StatusCode> {
    let t = target(&s, &m).await?;
    let res = async {
        if let MeasureResult::Od { od, raw } = t.r.measure(MeasureRequest::Od { n: 1 }).await? {
            s.legacy.dev(t.id(), |d| d.cache.od = Some((now_ms(), od, raw)));
        }
        Ok(())
    }
    .await;
    done(&s, &t, res)
}

async fn get_spectrum(State(s): S, Path((gain, m)): Path<(String, String)>) -> ApiResult<StatusCode> {
    let gain = gain_of(&gain)?;
    let t = target(&s, &m).await?;
    let res = async {
        let request = SpectrumRequest {
            bands: Band::ALL.to_vec(),
            gain,
            steps: 255,
            illumination: vec![],
            exclusive_optics: false,
        };
        if let MeasureResult::Spectrum { spectrum } = t.r.measure(MeasureRequest::Spectrum { request }).await? {
            let m: BTreeMap<String, f64> =
                spectrum.readings.iter().map(|r| (r.band.name().to_string(), r.counts as f64)).collect();
            s.legacy.dev(t.id(), |d| d.cache.spectrum = Some(m));
        }
        Ok(())
    }
    .await;
    done(&s, &t, res)
}

async fn calibrate_od(
    State(s): S,
    Path((item, m, value, value2)): Path<(String, String, String, String)>,
) -> ApiResult<StatusCode> {
    if item != "OD0" {
        return Err(ApiError::not_found(format!("unknown item {item:?}")));
    }
    let raw: f64 = value.parse().map_err(|_| ApiError::bad_request(format!("bad value {value:?}")))?;
    let actual: f64 = value2.parse().map_err(|_| ApiError::bad_request(format!("bad value {value2:?}")))?;
    let t = target(&s, &m).await?;
    // Legacy: a negative actual OD is set to 0.
    let res = t
        .r
        .calibrate_od(CalibrateOd { actual_od: actual.max(0.0), raw: Some(raw) })
        .await
        .map(|_| ())
        .map_err(ApiError::from);
    done(&s, &t, res)
}

// ---------------------------------------------------------------------------
// Features the adapter does not provide
// ---------------------------------------------------------------------------

async fn unsupported_custom(Path(_): Path<(String, String)>) -> ApiError {
    ApiError::unsupported("custom programs are not available in the new system (write a script instead)")
}

async fn unsupported_light(Path(_): Path<String>) -> ApiError {
    ApiError::unsupported("light actuation (optogenetics) is not available in the legacy UI; use a script")
}

async fn unsupported_characterise(Path(_): Path<(String, String)>) -> ApiError {
    ApiError::unsupported("device characterisation is not available (it did nothing in the legacy software either)")
}

// ---------------------------------------------------------------------------
// Experiment
// ---------------------------------------------------------------------------

async fn experiment(State(s): S, Path((value, m)): Path<(String, String)>) -> ApiResult<StatusCode> {
    let value: i32 = value.parse().map_err(|_| ApiError::bad_request(format!("bad value {value:?}")))?;
    let t = target(&s, &m).await?;
    let res = async {
        if value != 0 {
            t.r.start().await?;
            s.legacy.log(t.id(), "Experiment Started");
        } else {
            t.r.stop().await?;
            s.legacy.log(t.id(), "Experiment Stopped");
        }
        Ok(())
    }
    .await;
    done(&s, &t, res)
}

/// Legacy "reset": give every manually held resource back (outputs go to
/// their safe value) and forget the adapter's per-device state. It does not end
/// the experiment (use `POST /api/v1/experiments/current/end`).
async fn experiment_reset(State(s): S) -> ApiResult<StatusCode> {
    let t = target(&s, "0").await?;
    let res = async {
        for (ns, _) in RAW_RESOURCES {
            t.r.release_manual(ns.to_string()).await?;
        }
        Ok(())
    }
    .await;
    if res.is_ok() {
        s.legacy.dev(t.id(), |d| *d = DeviceUi::default());
        s.legacy.log(t.id(), "System Initialised");
    }
    done(&s, &t, res)
}

// ---------------------------------------------------------------------------
// /getSysdata/
// ---------------------------------------------------------------------------

async fn get_sysdata(State(s): S) -> ApiResult<AxJson<Json>> {
    let health = s.backend.sup().await.health().await?;
    s.backend.remember_entries(&health.reactors);
    let slot = s.legacy.effective_slot(&health.reactors);
    let entry = health.reactors.iter().find(|e| e.slot == Some(slot));
    let mut reactor_error = None;
    let (mut status, mut vars, mut hist) = (None, None, None);
    if let Some(e) = entry {
        let r = s.backend.reactor_at(&e.socket).await;
        let names: Vec<String> = {
            let mut v: Vec<String> = map::record_columns().into_iter().map(|c| c.2).collect();
            v.sort();
            v.dedup();
            v
        };
        // Three concurrent calls on one connection (backend::MAX_FAN_OUT).
        let (a, b, c) = futures::join!(
            r.status(),
            r.variables(),
            r.history(HistoryQuery { since_t_exp: None, names: Some(names) })
        );
        match a {
            Ok(x) => status = Some(x),
            Err(e) => reactor_error = Some(e.to_string()),
        }
        vars = b.ok();
        hist = c.ok();
    }
    let ui = entry.map(|e| s.legacy.snapshot(&e.device_id)).unwrap_or_default();
    let inp = Inputs {
        health: &health,
        slot,
        entry,
        status: status.as_ref(),
        vars: vars.as_ref(),
        hist: hist.as_ref(),
        ui: &ui,
        reactor_error,
        now: now_ms(),
    };
    Ok(AxJson(build_sysdata(&inp)))
}

/// Everything [`build_sysdata`] needs (pure, so it can be tested).
pub struct Inputs<'a> {
    pub health: &'a SystemHealth,
    pub slot: Slot,
    pub entry: Option<&'a ReactorEntry>,
    pub status: Option<&'a ReactorStatus>,
    pub vars: Option<&'a VarSnapshot>,
    pub hist: Option<&'a History>,
    pub ui: &'a DeviceUi,
    pub reactor_error: Option<String>,
    pub now: i64,
}

fn f(x: f64) -> Json {
    Json::from(if x.is_finite() { x } else { 0.0 })
}

struct V<'a>(Option<&'a VarSnapshot>);

impl V<'_> {
    fn num(&self, var: &str) -> Option<f64> {
        self.0.and_then(|s| num(s, var))
    }
    fn on(&self, var: &str) -> bool {
        self.0.is_some_and(|s| nonzero(s, var))
    }
    fn updated(&self, var: &str) -> Option<i64> {
        self.0?.vars.iter().find(|e| e.meta.name.as_str() == var)?.updated.map(|t| t.0)
    }
    fn matches(&self, var: &str, lit: map::Lit) -> bool {
        self.0.and_then(|s| s.get(var)).is_some_and(|v| lit.matches(v))
    }
}

/// The newer of a manual measurement and a variable.
fn latest(cache: Option<(i64, f64)>, var: Option<f64>, var_t: Option<i64>) -> f64 {
    match (cache, var) {
        (Some((t, c)), Some(_)) if var_t.is_none_or(|vt| t > vt) => c,
        (Some((_, c)), None) => c,
        (_, Some(v)) => v,
        (None, None) => 0.0,
    }
}

fn item_json(it: &Item, v: &V, ui: &DeviceUi) -> Json {
    let mut o = Map::new();
    let remembered = ui.targets.get(it.name).copied().unwrap_or(it.default);
    let (target, on) = match it.on {
        OnSpec::NonZero => {
            let cur = v.num(it.var).unwrap_or(0.0);
            if cur != 0.0 { (cur, true) } else { (remembered, false) }
        }
        OnSpec::NoFlag => (v.num(it.var).unwrap_or(it.default), false),
        OnSpec::Var { var, on, .. } => {
            (if it.var.is_empty() { 0.0 } else { v.num(it.var).unwrap_or(it.default) }, v.matches(var, on))
        }
    };
    o.insert("default".into(), f(it.default));
    o.insert("target".into(), f(target));
    o.insert("max".into(), f(it.max));
    o.insert("min".into(), f(it.min));
    o.insert("ON".into(), Json::from(on as i32));
    if let Some(wl) = map::wavelength(it.name) {
        o.insert("WL".into(), Json::from(wl));
    }
    if it.signed {
        o.insert("direction".into(), f(if target < 0.0 { -1.0 } else { 1.0 }));
        o.insert("thread".into(), Json::from(0));
    }
    Json::Object(o)
}

const CHANNELS: [&str; 14] = [
    "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "CLEAR", "NIR", "DARK", "ExtGPIO", "ExtINT",
    "FLICKER",
];

/// Builds the legacy `sysData` object of the UI device from the new state.
pub fn build_sysdata(i: &Inputs) -> Json {
    let v = V(i.vars);
    let mut d = Map::new();

    // Output items.
    for it in map::ITEMS {
        d.insert(it.name.to_string(), item_json(it, &v, i.ui));
    }
    if let Some(Json::Object(o)) = d.get_mut("LEDV") {
        o.insert("ScaleFactor".into(), f(v.num(map::LEDV_SCALE).unwrap_or(0.4)));
    }
    if let Some(Json::Object(o)) = d.get_mut("LASER650") {
        o.insert("name".into(), Json::from("LASER650"));
    }
    d.insert("Heat".into(), json!({"default": 0.0, "target": f(v.num("heater.duty").unwrap_or(0.0)),
        "max": 1.0, "min": 0.0, "ON": (v.on("heater.duty")) as i32, "record": []}));
    if let Some(Json::Object(o)) = d.get_mut("Thermostat") {
        o.insert("cycleTime".into(), f(30.0));
        o.insert("Integral".into(), f(0.0));
        o.insert("last".into(), f(-1.0));
    }
    d.insert("Chemostat".into(), json!({"ON": 0, "p1": 0.0, "p2": 0.1}));
    if let Some(Json::Object(o)) = d.get_mut("Zigzag") {
        o.insert("Zig".into(), f(0.04));
        o.insert("SwitchPoint".into(), Json::from(0));
    }
    d.insert(
        "GrowthRate".into(),
        json!({"current": f(v.num(map::GROWTH_RATE).unwrap_or(2.0)), "record": [], "default": 2.0}),
    );

    // Run state.
    let running = matches!(i.status.map(|s| &s.run_state), Some(RunState::Running | RunState::Paused { .. }));
    let started = i.status.is_some_and(|s| s.experiment.is_some());
    let start_time = match (&i.health.experiment, started) {
        (Some(e), true) => fmt_time(e.file.created.0),
        _ => " Waiting ".to_string(),
    };
    d.insert(
        "Experiment".into(),
        json!({"indicator": "USR0", "startTime": start_time, "startTimeRaw": 0, "ON": running as i32,
               "cycles": 0, "cycleTime": 60.0, "threadCount": 0}),
    );

    // OD.
    let od_cache = i.ui.cache.od.map(|(t, od, _)| (t, od));
    let od_now = latest(od_cache, v.num(map::OD_VALUE), v.updated(map::OD_VALUE));
    if let Some(Json::Object(o)) = d.get_mut("OD") {
        o.insert("current".into(), f(od_now));
        o.insert("Measuring".into(), Json::from(0));
        o.insert("record".into(), json!([]));
        o.insert("targetrecord".into(), json!([]));
        o.insert("Integral".into(), f(0.0));
        o.insert("Integral2".into(), f(0.0));
        o.insert("device".into(), Json::from("LASER650"));
    }
    let raw_cache = i.ui.cache.od.map(|(t, _, raw)| (t, raw));
    d.insert(
        "OD0".into(),
        json!({"target": f(v.num(map::OD_ZERO).unwrap_or(65000.0)),
               "raw": f(latest(raw_cache, v.num(map::OD_RAW), v.updated(map::OD_RAW))),
               "max": 100000.0, "min": 0.0,
               "LASERb": f(v.num(map::OD_CAL_B).unwrap_or(1.833)), "LASERa": f(v.num(map::OD_CAL_A).unwrap_or(0.226)),
               "LEDFa": 0.673, "LEDAa": 7.0}),
    );

    // Temperatures: the newer of a manual measurement and the sensor variable.
    for (obj, var, idx) in [
        ("ThermometerInternal", map::TEMP_INTERNAL, 0),
        ("ThermometerExternal", map::TEMP_EXTERNAL, 1),
        ("ThermometerIR", map::TEMP_IR, 2),
    ] {
        let cache = i.ui.cache.temps.and_then(|(t, a, b, c)| [a, b, c][idx].map(|x| (t, x)));
        let cur = latest(cache, v.num(var), v.updated(var));
        d.insert(obj.into(), json!({"current": f(cur), "record": []}));
    }

    // Light and custom programs (not supported; shown inert).
    d.insert(
        "Light".into(),
        json!({"target": 0.0, "default": 0.5, "max": 1.0, "min": 0.0, "ON": 0,
               "Excite": i.ui.light_excite, "record": []}),
    );
    d.insert(
        "Custom".into(),
        json!({"Status": 0.0, "default": 0.0, "Program": "C1", "ON": 0, "param1": 0, "param2": 0, "param3": 0.0, "record": []}),
    );

    // Fluorescence.
    for n in 1..=3usize {
        let fp = &i.ui.fp[n - 1];
        let (b, e1, e2) = match i.ui.cache.fp[n - 1] {
            Some(x) => x,
            None => (
                v.num(&map::fp_var(n, "base")).unwrap_or(0.0),
                v.num(&map::fp_var(n, "emit1")).unwrap_or(0.0),
                v.num(&map::fp_var(n, "emit2")).unwrap_or(0.0),
            ),
        };
        d.insert(
            format!("FP{n}"),
            json!({"ON": fp.on as i32, "LED": fp.led, "BaseBand": fp.base, "Emit1Band": fp.emit1,
                   "Emit2Band": fp.emit2, "Base": f(b), "Emit1": f(e1), "Emit2": f(e2),
                   "BaseRecord": [], "Emit1Record": [], "Emit2Record": [], "Gain": fp.gain}),
        );
    }

    // Spectrometer.
    let mut spectrum = Map::new();
    for c in CHANNELS {
        spectrum.insert(c.into(), f(i.ui.cache.spectrum.as_ref().and_then(|m| m.get(c)).copied().unwrap_or(0.0)));
    }
    let channels: Map<String, Json> = CHANNELS.iter().map(|c| (c.to_string(), Json::from(0))).collect();
    d.insert(
        "AS7341".into(),
        json!({"spectrum": spectrum, "channels": channels,
               "current": {"ADC0": 0, "ADC1": 0, "ADC2": 0, "ADC3": 0, "ADC4": 0, "ADC5": 0}}),
    );
    d.insert("biofilm".into(), json!({}));

    // History arrays.
    let points: &[chibio_api::data::HistoryPoint] = i.hist.map(|h| h.points.as_slice()).unwrap_or(&[]);
    let time_rec: Vec<Json> = points.iter().map(|p| f(p.t_exp)).collect();
    for (obj, key, var) in map::record_columns() {
        let arr: Vec<Json> = points.iter().map(|p| f(p.values.get(&var).copied().unwrap_or(0.0))).collect();
        if let Some(Json::Object(o)) = d.get_mut(&obj) {
            o.insert(key.into(), Json::Array(arr));
        }
    }
    d.insert("time".into(), json!({ "record": time_rec }));

    // Terminal.
    let mut lines: Vec<String> = i.ui.terminal.iter().cloned().collect();
    if let Some(st) = i.status {
        lines.extend(st.alerts.iter().rev().filter(|a| !i.ui.hidden_alerts.contains(*a)).map(|a| escape(a)));
    }
    d.insert("Terminal".into(), json!({ "text": lines.join("</br>") }));

    // Identity.
    let led = i.status.and_then(|s| s.led_version).or(None);
    let led_n = match led {
        Some(chibio_api::hal::LedVersion::V2) => 2,
        _ => 1,
    };
    d.insert("Version".into(), json!({"value": "Turbidostat V3.0", "LED": led_n}));
    d.insert(
        "DeviceID".into(),
        Json::from(i.entry.map(|e| e.device_id.to_string()).unwrap_or_default()),
    );
    d.insert("UIDevice".into(), Json::from(i.slot.to_string()));
    d.insert("present".into(), Json::from(i.entry.is_some() as i32));
    let mut present = Map::new();
    for sl in Slot::ALL {
        let p = i.health.reactors.iter().any(|e| e.slot == Some(sl) && e.hal_state != ReactorState::Absent);
        present.insert(sl.to_string(), Json::from(p as i32));
    }
    d.insert("presentDevices".into(), Json::Object(present));

    d.insert("Chibio".into(), chibio_extension(i));
    Json::Object(d)
}

/// The `Chibio` key: what the UI additions need beyond the legacy shape.
fn chibio_extension(i: &Inputs) -> Json {
    let t = &i.health.time;
    let experiment = i.health.experiment.as_ref().map(|e| {
        json!({"name": e.file.name, "folder": e.file.folder, "created": e.file.created.0,
               "created_text": fmt_time(e.file.created.0), "ended": e.file.ended.map(|x| x.0)})
    });
    let mut banners: Vec<Json> = vec![];
    let mut banner = |level: &str, text: String| banners.push(json!({"level": level, "text": text}));
    if i.health.hal.is_none() {
        banner("danger", "The hardware service (HAL) is not reachable; reactors cannot be controlled.".into());
    }
    if let Some(e) = &i.reactor_error {
        banner("danger", format!("The reactor process is not reachable: {e}"));
    }
    if let Some(e) = i.entry {
        match &e.hal_state {
            ReactorState::Faulted { reason } => banner("danger", format!("Reactor {} is faulted: {reason}", e.device_id)),
            ReactorState::Absent => banner("warning", format!("Reactor {} is not plugged in.", e.device_id)),
            ReactorState::Ready => {}
        }
        match &e.process {
            ProcessState::Restarting { attempt, last_exit, .. } => banner(
                "warning",
                format!("The reactor process is restarting (attempt {attempt}, last exit: {last_exit})."),
            ),
            ProcessState::Stopped => banner("warning", "The reactor process is stopped.".into()),
            _ => {}
        }
    }
    if let Some(st) = i.status {
        if let Some(l) = &st.heater_lock {
            banner(
                "danger",
                format!("Heater locked by the thermal interlock ({:?}{}).", l.reason, if l.latched { ", latched" } else { "" }),
            );
        }
        match &st.run_state {
            RunState::Paused { reason } => banner("warning", format!("The run is paused: {reason}")),
            RunState::Idle { error: Some(e) } => banner("warning", format!("The run could not be resumed: {e}")),
            _ => {}
        }
        for sc in &st.scripts {
            match (&sc.state, &sc.last_error) {
                (ScriptState::Failed { error }, _) => {
                    banner("danger", format!("Script {} failed and was stopped: {error}", sc.name))
                }
                (_, Some(err)) if sc.consecutive_failures > 0 => {
                    let at = match (err.line, err.column) {
                        (Some(l), Some(c)) => format!(" (line {l}, column {c})"),
                        (Some(l), None) => format!(" (line {l})"),
                        _ => String::new(),
                    };
                    banner(
                        "warning",
                        format!("Script {}: {}{at} [{} consecutive failures]", sc.name, err.message, sc.consecutive_failures),
                    );
                }
                _ => {}
            }
        }
    }
    json!({
        "clock": {
            "trust": t.trust, "trusted": t.trust.is_trusted(), "now": t.now.0,
            "unconfirmed_since": t.unconfirmed_since.map(|x| x.0),
            "unconfirmed": t.trust == ClockTrust::Unconfirmed,
        },
        "experiment": experiment,
        "reactor": i.entry.map(|e| json!({
            "device_id": e.device_id, "slot": e.slot, "name": e.name,
            "run_state": i.status.map(|s| &s.run_state).or(e.run_state.as_ref()),
            "joined": i.status.map(|s| s.joined).unwrap_or(false),
        })),
        "banners": banners,
    })
}
