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
use crate::backend::{Lane, Reactor};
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
        .route("/SetCustom/{program}/{status}", post(set_custom))
        .route("/SetLightActuation/{excite}", post(set_light))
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
    target_in(s, m, Lane::Normal).await
}

async fn target_in(s: &AppState, m: &str, lane: Lane) -> ApiResult<Target> {
    let entries = s.backend.entries_in(lane).await?;
    let slot = if m == "0" || m.is_empty() {
        s.legacy.effective_slot(&entries)
    } else {
        Slot::from_str(m).map_err(|e| ApiError::bad_request(e.to_string()))?
    };
    let entry = entries
        .into_iter()
        .find(|e| e.slot == Some(slot))
        .ok_or_else(|| ApiError::not_found(format!("no reactor in {slot}")))?;
    let r = s.backend.reactor_at_in(&entry.socket, lane).await?;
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

/// What the adapter sees of a reactor's variables: the live snapshot plus the
/// *pending run configuration*. The scripts are loaded at the first start of a
/// run in an experiment, so before that `cycle.*` etc. do not exist as
/// variables; their values then are the `initial_values` of the run config
/// (which the start applies), and the scripts are the config's scripts.
pub struct V<'a> {
    snap: Option<&'a VarSnapshot>,
    cfg: Option<RunConfig>,
}

impl<'a> V<'a> {
    pub fn new(snap: Option<&'a VarSnapshot>, status: Option<&ReactorStatus>) -> Self {
        let cfg = status.map(|s| s.run_config.clone().unwrap_or_else(RunConfig::standard));
        V { snap, cfg }
    }

    /// The script `name` is part of the run configuration.
    pub fn attached(&self, script: &str) -> bool {
        self.cfg.as_ref().is_some_and(|c| c.scripts.iter().any(|s| s.name == script))
    }

    /// The variable exists now, or will once the attached script is loaded.
    pub fn exists(&self, var: &str) -> bool {
        self.snap.is_some_and(|s| s.get(var).is_some()) || self.attached(var.split('.').next().unwrap_or(""))
    }

    pub fn value(&self, var: &str) -> Option<Value> {
        if let Some(v) = self.snap.and_then(|s| s.get(var)) {
            return Some(v.clone());
        }
        self.cfg.as_ref()?.initial_values.iter().find(|(k, _)| k.as_str() == var).map(|(_, v)| v.clone())
    }

    pub fn num(&self, var: &str) -> Option<f64> {
        self.value(var).and_then(|v| v.as_f64())
    }

    /// A non-zero number.
    pub fn on(&self, var: &str) -> bool {
        self.num(var).is_some_and(|x| x != 0.0)
    }

    pub fn matches(&self, var: &str, lit: map::Lit) -> bool {
        self.value(var).is_some_and(|v| lit.matches(&v))
    }

    /// The ON flag `var == on`; `default_on` while the variable has no value
    /// (scripts not loaded and no initial value yet).
    pub fn is_on(&self, var: &str, on: map::Lit, default_on: bool) -> bool {
        match self.value(var) {
            Some(v) => on.matches(&v),
            None => default_on,
        }
    }

    pub fn flag(&self, var: &str) -> Option<bool> {
        match self.value(var) {
            Some(Value::Bool(b)) => Some(b),
            _ => None,
        }
    }

    pub fn text(&self, var: &str) -> Option<String> {
        match self.value(var) {
            Some(Value::String(s)) => Some(s),
            _ => None,
        }
    }

    /// When the live variable was last written (`None`: not live or never).
    pub fn updated(&self, var: &str) -> Option<i64> {
        self.snap?.vars.iter().find(|e| e.meta.name.as_str() == var)?.updated.map(|t| t.0)
    }
}

/// The target variable and ON flag of `it` right now: the script option
/// (`alt`) while that script is attached, else the raw variable.
fn resolve(it: &Item, v: &V) -> (&'static str, OnSpec) {
    if let Some(a) = &it.alt {
        if let OnSpec::Var { var, .. } = a.on {
            if v.exists(var) {
                return (a.var, a.on);
            }
        }
    }
    (it.var, it.on)
}

/// A variable snapshot plus the status, loaded concurrently (2 calls).
struct Loaded {
    snap: VarSnapshot,
    status: ReactorStatus,
}

impl Loaded {
    fn v(&self) -> V<'_> {
        V::new(Some(&self.snap), Some(&self.status))
    }
}

async fn load(t: &Target) -> ApiResult<Loaded> {
    let (a, b) = futures::join!(t.r.variables(), t.r.status());
    Ok(Loaded { snap: a?, status: b? })
}

/// The run configuration as it will be (standard if never configured).
fn config_of(status: &ReactorStatus) -> RunConfig {
    status.run_config.clone().unwrap_or_else(RunConfig::standard)
}

/// Whether `var` is a script variable (`<script>.<name>`), not a raw resource.
fn is_script_var(var: &str) -> bool {
    let ns = var.split('.').next().unwrap_or("");
    !RAW_RESOURCES.iter().any(|(r, _)| *r == ns) && !["temp", "od", "device"].contains(&ns)
}

/// Writes variables. A script variable that does not exist yet (the run was
/// never started, so the scripts are not loaded) is stored in the run
/// configuration's initial values instead, which the first start applies; all
/// such values go into one `configure`. Everything else is a plain
/// `set_variable` and fails as the reactor decides (`resource_busy`, ...).
async fn write_many(r: &Reactor, vars: Vec<(String, Value)>) -> ApiResult<()> {
    let mut pending: Vec<(String, Value)> = vec![];
    for (var, v) in vars {
        let name = VarName::new(&var).map_err(|e| ApiError::bad_request(e.to_string()))?;
        match r.set_variable(name, v.clone()).await {
            Ok(_) => {}
            Err(ControlError::UnknownVariable { .. }) if is_script_var(&var) => pending.push((var, v)),
            Err(e) => return Err(e.into()),
        }
    }
    if pending.is_empty() {
        return Ok(());
    }
    let _edit = r.serialise().await;
    let mut cfg = config_of(&r.status().await?);
    for (var, v) in pending {
        let ns = var.split('.').next().unwrap_or("");
        if !cfg.scripts.iter().any(|s| s.name == ns) {
            return Err(ControlError::UnknownVariable { name: var }.into());
        }
        let name = VarName::new(&var).map_err(|e| ApiError::bad_request(e.to_string()))?;
        cfg.initial_values.insert(name, v);
    }
    r.configure(cfg).await?;
    Ok(())
}

async fn write(r: &Reactor, var: &str, v: Value) -> ApiResult<()> {
    write_many(r, vec![(var.to_string(), v)]).await
}

/// Changes the run configuration (attaching / detaching scripts). Only
/// possible until the first start in the experiment; the reactor answers
/// `invalid_state` afterwards.
async fn edit_config(r: &Reactor, f: impl FnOnce(&mut RunConfig)) -> ApiResult<()> {
    // Read-modify-write: serialised per device, or concurrent edits lose one.
    let _edit = r.serialise().await;
    let mut cfg = config_of(&r.status().await?);
    f(&mut cfg);
    r.configure(cfg).await?;
    Ok(())
}

fn attach(cfg: &mut RunConfig, script: &str) {
    if !cfg.scripts.iter().any(|s| s.name == script) {
        cfg.scripts.push(ScriptSpec {
            name: script.to_string(),
            source: ScriptSource::Library { path: map::library_path(script) },
        });
    }
}

fn detach(cfg: &mut RunConfig, script: &str) {
    cfg.scripts.retain(|s| s.name != script);
    let prefix = format!("{script}.");
    cfg.initial_values.retain(|k, _| !k.as_str().starts_with(&prefix));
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
    s.backend.sup().await?.rescan().await?;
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
        let ld = load(&t).await?;
        let (var, on) = resolve(it, &ld.v());
        match on {
            // A raw output: the target only reaches the hardware while it is on.
            OnSpec::NonZero => {
                if ld.v().on(var) { write(&t.r, var, Value::Float(value)).await } else { Ok(()) }
            }
            _ => write(&t.r, var, Value::Float(value)).await,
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
        let ld = load(&t).await?;
        let v = ld.v();
        let (var, on_spec) = resolve(it, &v);
        match on_spec {
            OnSpec::NonZero => {
                let want = match force {
                    0 => false,
                    1 => true,
                    _ => !v.on(var),
                };
                let level = if want { s.legacy.target_of(t.id(), it) } else { 0.0 };
                write(&t.r, var, Value::Float(level)).await
            }
            OnSpec::Var { var: flag, on, off, default_on } => {
                let now_on = v.is_on(flag, on, default_on);
                let want = match force {
                    0 => false,
                    1 => true,
                    _ => !now_on,
                };
                write(&t.r, flag, if want { on.value() } else { off.value() }).await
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
        let ld = load(&t).await?;
        let v = ld.v();
        // The cycle's pumps: the direction is an option of the script.
        if !it.dir.is_empty() && v.exists(it.dir) {
            let cur = v.num(it.dir).unwrap_or(1.0);
            let new = if cur < 0.0 { 1.0 } else { -1.0 };
            return write(&t.r, it.dir, Value::Float(new)).await;
        }
        let flipped = -s.legacy.target_of(t.id(), it);
        s.legacy.dev(t.id(), |d| d.targets.insert(it.name.to_string(), flipped));
        match v.num(it.var) {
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

/// The FP settings of `n`: the cycle's `fp<n>_*` options (live or pending),
/// else the adapter's own defaults (no cycle script attached).
pub fn fp_of(v: &V, ui: &DeviceUi, n: usize) -> Fp {
    let d = &ui.fp[n - 1];
    let text = |field: &str, def: &String| v.text(&map::fp_var(n, field)).unwrap_or_else(|| def.clone());
    Fp {
        on: v.flag(&map::fp_var(n, "enabled")).unwrap_or(d.on),
        led: text("led", &d.led),
        base: text("base_band", &d.base),
        emit1: text("emit1_band", &d.emit1),
        emit2: text("emit2_band", &d.emit2),
        gain: v.num(&map::fp_var(n, "gain")).map(|g| format!("x{}", g as i64)).unwrap_or_else(|| d.gain.clone()),
    }
}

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
    let res = async {
        let ld = load(&t).await?;
        let ui = s.legacy.snapshot(t.id());
        // As in the legacy code, the same call switches the measurement on and off.
        let on = !fp_of(&ld.v(), &ui, n).on;
        let mut sets: Vec<(String, Value)> = vec![(map::fp_var(n, "enabled"), Value::Bool(on))];
        if on {
            sets.push((map::fp_var(n, "led"), Value::String(excite.clone())));
            sets.push((map::fp_var(n, "base_band"), Value::String(base.clone())));
            sets.push((map::fp_var(n, "emit1_band"), Value::String(emit1.clone())));
            sets.push((map::fp_var(n, "emit2_band"), Value::String(emit2.clone())));
            sets.push((map::fp_var(n, "gain"), Value::Int(gain_n as i64)));
        }
        write_many(&t.r, sets).await?;
        // Fallback state for a reactor without the cycle script.
        s.legacy.dev(t.id(), |d| {
            let f = &mut d.fp[n - 1];
            f.on = on;
            if on {
                f.led = excite;
                f.base = base;
                f.emit1 = emit1;
                f.emit2 = emit2;
                f.gain = gain;
            }
        });
        Ok(())
    }
    .await;
    done(&s, &t, res)
}

fn parse_band(name: &str) -> ApiResult<Band> {
    serde_json::from_value(Json::String(name.to_string())).map_err(|_| ApiError::bad_request(format!("bad band {name:?}")))
}

async fn measure_fp(State(s): S, Path(m): Path<String>) -> ApiResult<StatusCode> {
    let t = target(&s, &m).await?;
    let res = async {
        let ld = load(&t).await?;
        let ui = s.legacy.snapshot(t.id());
        for n in 1..=3usize {
            let f = fp_of(&ld.v(), &ui, n);
            if !f.on {
                continue;
            }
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
                s.legacy.dev(t.id(), |d| d.cache.fp[n - 1] = Some((base, e1, e2)));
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
// Light actuation and custom programs (std/light.rhai, std/custom/c1..c6.rhai)
// ---------------------------------------------------------------------------
//
// Scripts can only be attached through the run configuration, which is fixed
// at the first start of a run in an experiment. So both switches work on a
// reactor that has not been started yet (they edit the configuration; the
// options travel as initial values) and report the reactor's `invalid_state`
// afterwards, except that an attached light script can still be switched with
// its `enabled` option.

/// `/SetLightActuation/<Excite>`: toggles the light script. On: attaches it
/// (with the cycle it needs) or sets `light.enabled`; `light.led` = `Excite`
/// and `light.level` = the LED's remembered target (legacy: the LED's own
/// target). Off: `light.enabled = false` (the LED goes off within 2 s), or
/// detaches the script if it is not loaded yet.
async fn set_light(State(s): S, Path(excite): Path<String>) -> ApiResult<StatusCode> {
    if !map::LIGHT_LEDS.contains(&excite.as_str()) {
        return Err(ApiError::bad_request(format!(
            "light actuation can use {} (not {excite:?})",
            map::LIGHT_LEDS.join(", ")
        )));
    }
    let t = target(&s, "0").await?;
    let res = async {
        let ld = load(&t).await?;
        let v = ld.v();
        let loaded = ld.snap.get(map::LIGHT_ENABLED).is_some();
        let is_on = v.attached(map::LIGHT_SCRIPT) && v.flag(map::LIGHT_ENABLED).unwrap_or(true);
        if is_on {
            if loaded {
                write(&t.r, map::LIGHT_ENABLED, Value::Bool(false)).await
            } else {
                edit_config(&t.r, |c| detach(c, map::LIGHT_SCRIPT)).await
            }
        } else {
            let it = map::item(&excite).ok_or_else(|| ApiError::bad_request("unknown LED"))?;
            let level = s.legacy.target_of(t.id(), it);
            if v.attached(map::LIGHT_SCRIPT) {
                let sets = vec![
                    (map::LIGHT_LED.to_string(), Value::String(excite.clone())),
                    (map::LIGHT_LEVEL.to_string(), Value::Float(level)),
                    (map::LIGHT_ENABLED.to_string(), Value::Bool(true)),
                ];
                write_many(&t.r, sets).await?;
            } else {
                let name = |n: &str| VarName::new(n).expect("valid variable name");
                edit_config(&t.r, |c| {
                    attach(c, map::CYCLE_SCRIPT);
                    attach(c, map::LIGHT_SCRIPT);
                    c.initial_values.insert(name(map::LIGHT_LED), Value::String(excite.clone()));
                    c.initial_values.insert(name(map::LIGHT_LEVEL), Value::Float(level));
                    c.initial_values.insert(name(map::LIGHT_ENABLED), Value::Bool(true));
                })
                .await?;
            }
            s.legacy.dev(t.id(), |d| d.light_excite = excite.clone());
            Ok(())
        }
    }
    .await;
    done(&s, &t, res)
}

/// `/SetCustom/<Program>/<Status>`: toggles the custom program. On: attaches
/// `std/custom/c<N>.rhai` (with the cycle) and passes `Status` as the
/// program's set-point (C1-C3) or start time point (C4-C6). Off: detaches it.
/// Needs a reactor that has not been started in this experiment yet (the
/// scripts are fixed afterwards: the reactor answers `invalid_state`).
async fn set_custom(State(s): S, Path((program, status)): Path<(String, String)>) -> ApiResult<StatusCode> {
    let c = map::custom(&program).ok_or_else(|| ApiError::not_found(format!("unknown custom program {program:?}")))?;
    let status: f64 = status.parse().map_err(|_| ApiError::bad_request(format!("bad status {status:?}")))?;
    if !status.is_finite() {
        return Err(ApiError::bad_request("status must be finite"));
    }
    let t = target(&s, "0").await?;
    let res = async {
        // Decided on the configuration as it is under the edit lock.
        edit_config(&t.r, |cfg| {
            let attached: Vec<&'static map::Custom> =
                map::CUSTOMS.iter().filter(|c| cfg.scripts.iter().any(|s| s.name == c.script)).collect();
            if !attached.is_empty() {
                // Legacy: the switch turns a running program off.
                attached.iter().for_each(|a| detach(cfg, a.script));
            } else {
                attach(cfg, map::CYCLE_SCRIPT);
                attach(cfg, c.script);
                let name = VarName::new(c.var(c.status_set)).expect("valid variable name");
                cfg.initial_values.insert(name, Value::Float(status));
            }
        })
        .await
    }
    .await;
    done(&s, &t, res)
}

// ---------------------------------------------------------------------------
// Features the adapter does not provide
// ---------------------------------------------------------------------------

async fn unsupported_characterise(Path(_): Path<(String, String)>) -> ApiError {
    ApiError::unsupported("device characterisation is not available (it did nothing in the legacy software either)")
}

// ---------------------------------------------------------------------------
// Experiment
// ---------------------------------------------------------------------------

async fn experiment(State(s): S, Path((value, m)): Path<(String, String)>) -> ApiResult<StatusCode> {
    let value: i32 = value.parse().map_err(|_| ApiError::bad_request(format!("bad value {value:?}")))?;
    // A stop must not wait behind ordinary requests.
    let t = target_in(&s, &m, if value == 0 { Lane::Urgent } else { Lane::Normal }).await?;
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
    let t = target_in(&s, "0", Lane::Urgent).await?;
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
    let health = s.backend.sup().await?.health().await?;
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
        match r {
            Ok(r) => {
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
            Err(e) => reactor_error = Some(e.to_string()),
        }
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
    let (tvar, on_spec) = resolve(it, v);
    let (target, on) = match on_spec {
        OnSpec::NonZero => {
            let cur = v.num(tvar).unwrap_or(0.0);
            if cur != 0.0 { (cur, true) } else { (remembered, false) }
        }
        OnSpec::NoFlag => (v.num(tvar).unwrap_or(it.default), false),
        OnSpec::Var { var, on, default_on, .. } => {
            (if tvar.is_empty() { 0.0 } else { v.num(tvar).unwrap_or(it.default) }, v.is_on(var, on, default_on))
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
        let negative = match (it.dir.is_empty(), v.num(it.dir)) {
            (false, Some(d)) => d < 0.0,
            _ => target < 0.0,
        };
        o.insert("direction".into(), f(if negative { -1.0 } else { 1.0 }));
        o.insert("thread".into(), Json::from(0));
    }
    Json::Object(o)
}

/// The legacy `Custom` object: the attached custom program (`c1`..`c6`), its
/// set-point / time point as `Status` and its exports as `param1..3`.
fn custom_json(c: Option<&map::Custom>, v: &V) -> Json {
    let Some(c) = c else {
        return json!({"Status": 0.0, "default": 0.0, "Program": "C1", "ON": 0, "param1": 0, "param2": 0, "param3": 0.0, "record": []});
    };
    let status = v.num(&c.var(c.status_show)).or_else(|| v.num(&c.var(c.status_set))).unwrap_or(0.0);
    let param = |k: usize| if c.params[k].is_empty() { 0.0 } else { v.num(&c.var(c.params[k])).unwrap_or(0.0) };
    json!({"Status": f(status), "default": 0.0, "Program": c.program, "ON": 1,
           "param1": f(param(0)), "param2": f(param(1)), "param3": f(param(2)), "record": []})
}

const CHANNELS: [&str; 14] = [
    "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "CLEAR", "NIR", "DARK", "ExtGPIO", "ExtINT",
    "FLICKER",
];

/// Builds the legacy `sysData` object of the UI device from the new state.
pub fn build_sysdata(i: &Inputs) -> Json {
    let v = V::new(i.vars, i.status);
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
    d.insert("Heat".into(), json!({"default": 0.0, "target": f(v.num(map::HEATER_DUTY).unwrap_or(0.0)),
        "max": 1.0, "min": 0.0, "ON": (v.on(map::HEATER_DUTY)) as i32, "record": []}));
    if let Some(Json::Object(o)) = d.get_mut("Thermostat") {
        o.insert("cycleTime".into(), f(30.0));
        o.insert("Integral".into(), f(0.0));
        o.insert("last".into(), f(-1.0));
    }
    d.insert(
        "Chemostat".into(),
        json!({"ON": v.matches(map::MODE, map::Lit::Str("chemostat")) as i32,
               "p1": f(v.num(map::CHEMOSTAT_P1).unwrap_or(0.0)), "p2": 0.1}),
    );
    if let Some(Json::Object(o)) = d.get_mut("Zigzag") {
        o.insert("Zig".into(), f(v.num(map::ZIGZAG_WIDTH).unwrap_or(0.04)));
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
               "cycles": v.num(map::CYCLES).unwrap_or(0.0) as i64, "cycleTime": 60.0, "threadCount": 0}),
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

    // Light actuation: ON = the light script is attached and enabled.
    let light_on = v.attached(map::LIGHT_SCRIPT) && v.flag(map::LIGHT_ENABLED).unwrap_or(true);
    let excite = if v.attached(map::LIGHT_SCRIPT) {
        v.text(map::LIGHT_LED).unwrap_or_else(|| i.ui.light_excite.clone())
    } else {
        i.ui.light_excite.clone()
    };
    d.insert(
        "Light".into(),
        json!({"target": f(v.num(map::LIGHT_LEVEL).unwrap_or(0.1)), "default": 0.5, "max": 1.0, "min": 0.0,
               "ON": light_on as i32, "Excite": excite, "active": v.flag(map::LIGHT_ACTIVE).unwrap_or(false),
               "record": []}),
    );
    // Custom programs: ON = one of the `c1`..`c6` scripts is attached.
    let custom = map::CUSTOMS.iter().find(|c| v.attached(c.script));
    d.insert("Custom".into(), custom_json(custom, &v));

    // Fluorescence (the cycle's `fp<n>_*` options; the adapter's own state without the cycle).
    for n in 1..=3usize {
        let fp = fp_of(&v, i.ui, n);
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
        // Samples come from several sources (every handler run adds one), so a
        // point may lack a column (`cycle.od` is only in the cycle's own
        // samples): carry the last value forward (0 before the first).
        let mut last = 0.0;
        let arr: Vec<Json> = points
            .iter()
            .map(|p| {
                last = p.values.get(&var).copied().unwrap_or(last);
                f(last)
            })
            .collect();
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
            RunState::WaitingForReactor { resume_pending: true } => {
                banner("info", "Waiting for the reactor to become ready; the run resumes by itself.".into())
            }
            RunState::WaitingForReactor { resume_pending: false } => {
                banner("info", "Waiting for the reactor to become ready.".into())
            }
            RunState::Stopping => banner("info", "The run is stopping.".into()),
            _ => {}
        }
        // Recent problems the reactor reports (newest first, at most 3; the
        // status terminal lists them all, ClearTerminal hides them).
        for a in st.alerts.iter().rev().filter(|a| !i.ui.hidden_alerts.contains(*a)).take(3) {
            banner("info", format!("Alert: {a}"));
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
    // The attached scripts and where they come from (the run configuration;
    // the reactor copies them into the experiment at the first start).
    let scripts: Vec<Json> = i
        .status
        .map(|st| {
            let cfg = st.run_config.clone().unwrap_or_else(RunConfig::standard);
            cfg.scripts
                .iter()
                .map(|sp| {
                    let source = match &sp.source {
                        ScriptSource::Library { path } => format!("library:{path}"),
                        ScriptSource::Inline { .. } => "inline".to_string(),
                    };
                    let state = st.scripts.iter().find(|x| x.name == sp.name).map(|x| &x.state);
                    json!({"name": sp.name, "source": source, "state": state})
                })
                .collect()
        })
        .unwrap_or_default();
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
            "paused": matches!(i.status.map(|s| &s.run_state), Some(RunState::Paused { .. })),
            "t_tentative": i.status.map(|s| s.t_tentative).unwrap_or(false),
        })),
        "scripts": scripts,
        "banners": banners,
    })
}
