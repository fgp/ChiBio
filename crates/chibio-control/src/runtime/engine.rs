//! One script's Rhai engine: limits, the registered API, the device-variable
//! resolver, the `state` namespace and the load phase (docs/controlscripts.md;
//! docs/design.md, "The script runtime").
//!
//! # How device variables work
//! * [`Engine::on_var`] resolves a namespace name (`heater`, `temp`,
//!   `thermostat`, …, and `state`) to a small handle object, **as a shared
//!   value**: Rhai marks every resolver result read-only, but for shared
//!   values it checks the inner value, which stays writable. That is what
//!   makes `hw.heater.duty = 0.3` work.
//! * The resolver is engine-level, so it works in helper functions too. It
//!   skips names that are in scope (a local `let temp = 5;` shadows the
//!   namespace) and variables Rhai already resolved to a scope slot.
//! * `hw.heater.duty` has no property getter, so Rhai falls back to the string
//!   indexer registered on the handle type: reads go to the store, writes go
//!   through [`Store::write`] with this script as the writer (ownership, type
//!   and range checks become ordinary script errors).
//!
//! # Budgets and stopping
//! Rhai's own operation limit counts per call; we need "per stretch between
//! runtime calls", so the progress callback does the accounting itself:
//! the *blocking* runtime calls (`measure_*`, `read_temperatures`)
//! reset the operation count. The callback also checks
//! the stop flag on every operation. Stops, deadlines and budget overruns are
//! `ErrorTerminated`, which `try`/`catch` in a script cannot swallow.
//!
//! # Constants
//! Top-level `const`s are kept in the per-script scope (visible directly in
//! handlers), registered as a global module of the engine (visible directly
//! in helpers), and re-declared at the start of every handler call so
//! `global::NAME` works as in plain Rhai.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use chibio_api::RAW_RESOURCES;
use chibio_api::control::ControlError;
use chibio_api::data::events;
use chibio_api::hal::{HalError, OutputLevel};
use chibio_api::ids::{Band, Output};
use chibio_api::vars::{
    DEVICE_NAMESPACE,
    Owner, Value, VarKind, VarMeta, VarName, VarRole, VarType, is_identifier,
};
#[cfg(test)]
use chibio_clock::WaitOutcome;
use chibio_clock::{MonoTime, Signal};
use rhai::packages::{
    BasicArrayPackage, BasicMapPackage, BasicMathPackage, BitFieldPackage, CorePackage,
    LogicPackage, MoreStringPackage, Package,
};
use rhai::{
    AST, Array, Dynamic, Engine, EvalAltResult, ImmutableString, Map, Module, Position, Scope,
    Shared,
};

use super::Env;
use super::convert::{dynamic_to_value, num, type_name, value_to_dynamic};
use super::state::{Kind, StateStore};

type RResult<T> = Result<T, Box<EvalAltResult>>;

/// A declared event (`every(p)` / `after(d)` / `event("src.name")`).
#[derive(Clone, Debug, PartialEq)]
pub enum EventSpec {
    Every(f64),
    After(f64),
    /// A named event of this reactor, by full name `<source>.<name>`
    /// (docs/controlscripts.md, "Event sources").
    Event(String),
    /// `on(activate, "handler")`: the activation check (docs/design.md,
    /// "Lifecycle of experiments and scripts"). Not an event: the handler runs synchronously at each
    /// activation and may refuse it by throwing.
    Activate,
}

/// Most `emit` / `emit_after` calls in one run (docs/controlscripts.md, "Limits, deadlines and failures").
pub(crate) const MAX_EMITS_PER_RUN: usize = 100;
/// Longest `emit_after` delay (s).
pub(crate) const MAX_EMIT_DELAY_S: f64 = 86_400.0;
/// Event names the runtime reserves (docs/controlscripts.md, "Event sources").
const RESERVED_EVENTS: [&str; 2] = ["failed", "stopped"];

/// What a script's top level declared.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Declarations {
    /// Exports and options (`<script>.<name>`), in declaration order.
    pub vars: Vec<VarMeta>,
    /// Owned raw namespaces.
    pub owns: Vec<String>,
    /// `on(event, handler)` at the top level, in declaration order.
    pub events: Vec<(EventSpec, String)>,
    /// Scripts that must be attached too (`needs([...])`).
    pub needs: Vec<String>,
    /// `describe(#{ title, description, standard })`.
    pub title: Option<String>,
    pub description: Option<String>,
    pub standard: bool,
}

/// Bookkeeping of the handler run in progress.
#[derive(Default)]
pub(crate) struct RunInfo {
    /// Absolute deadline of the run (None: loading / not in a run).
    pub deadline: Option<MonoTime>,
    /// Its length, for messages.
    pub deadline_len: Duration,
    pub handler: String,
    /// `on(after(..))` calls made by this run: `(handler, d, when called)`.
    /// The due experiment time is computed when the run commits, so a time
    /// shift in between cannot make it early.
    pub pending_after: Vec<(String, f64, MonoTime)>,
    /// Device-variable writes of this run (checked, coerced), in the order
    /// of their last write. Applied all at once when the run commits.
    pub pending_writes: Vec<(String, Value)>,
    /// `record()` rows of this run, written when the run commits.
    pub pending_records: Vec<BTreeMap<String, Value>>,
    /// `emit` / `emit_after` calls of this run: `(full name, delay s, when
    /// called)`. Published when the run commits.
    pub pending_emits: Vec<(String, f64, MonoTime)>,
    /// `pump_run` / `pulse` calls of this run, issued when it commits.
    pub pending_actions: Vec<ActionReq>,
    /// The "effects before a blocking call" warning was given in this run.
    pub warned_blocking: bool,
    /// `deactivate()` was called: the script switches itself off when the
    /// run has committed.
    pub deactivate: bool,
}

/// The effects of a handler run, applied together when it commits.
#[derive(Default)]
pub(crate) struct RunEffects {
    pub afters: Vec<(String, f64, MonoTime)>,
    pub writes: Vec<(String, Value)>,
    pub records: Vec<BTreeMap<String, Value>>,
    pub emits: Vec<(String, f64, MonoTime)>,
    pub actions: Vec<ActionReq>,
    pub deactivate: bool,
}

/// A `pump_run` / `pulse` call (docs/controlscripts.md, "Timed actions").
#[derive(Clone, Debug)]
pub(crate) struct ActionReq {
    /// The resource namespace (`pump2`, `led_d`, `uv`, …).
    pub ns: String,
    pub action: chibio_api::hal::TimedAction,
    pub duration: Duration,
    /// The completion event's name (without the script prefix).
    pub done: Option<String>,
}

/// State shared between a script's engine (native functions) and its
/// thread / the host.
pub(crate) struct ScriptCtx {
    pub name: String,
    pub owner: Owner,
    pub env: Arc<Env>,
    namespaces: Arc<HashSet<String>>,
    loading: AtomicBool,
    pub decl: Mutex<Declarations>,
    pub state: Mutex<StateStore>,
    /// Set to stop the script; with `stop_sig` raised.
    pub stop: AtomicBool,
    /// Interrupts blocking waits (raised on stop).
    pub stop_sig: Signal,
    /// Wakes the idle thread (stop, resume, new timers, time shift).
    pub wake: Signal,
    /// An activation check is running: the script may only read (no
    /// hardware, no writes, no events, no `state` changes).
    check_mode: AtomicBool,
    pub run: Mutex<RunInfo>,
    /// The current run hit its deadline.
    pub deadline_hit: AtomicBool,
    last_ops: AtomicU64,
    ops_base: AtomicU64,
    /// Script function name → arities.
    fns: Mutex<HashMap<String, Vec<usize>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn rt(msg: impl Into<String>) -> Box<EvalAltResult> {
    EvalAltResult::ErrorRuntime(Dynamic::from(msg.into()), Position::NONE).into()
}

fn terminated(msg: impl Into<String>) -> Box<EvalAltResult> {
    EvalAltResult::ErrorTerminated(Dynamic::from(msg.into()), Position::NONE).into()
}

/// Message of a store error as a script sees it (docs/controlscripts.md, "Checked writes").
pub(crate) fn var_error(e: &ControlError) -> String {
    match e {
        ControlError::UnknownVariable { name } => format!("unknown variable '{name}'"),
        ControlError::ReadOnly { name, reason } => format!("'{name}' is {reason}"),
        ControlError::OutOfRange { name, value, .. } => format!("'{name}' = {value}: {}", {
            let s = e.to_string();
            s.strip_prefix(name.as_str()).unwrap_or(&s).trim().to_string()
        }),
        ControlError::TypeMismatch { .. } => e.to_string(),
        ControlError::InvalidArgument { message } => message.clone(),
        e => e.to_string(),
    }
}

fn hal_error(what: &str, e: &HalError) -> Box<EvalAltResult> {
    rt(format!("{what}: HAL: {e}"))
}

impl ScriptCtx {
    fn new(name: &str, env: Arc<Env>, namespaces: Arc<HashSet<String>>) -> Self {
        ScriptCtx {
            name: name.to_string(),
            owner: Owner::Script(name.to_string()),
            env,
            namespaces,
            loading: AtomicBool::new(true),
            decl: Mutex::new(Declarations::default()),
            state: Mutex::new(StateStore::new_loading()),
            stop: AtomicBool::new(false),
            stop_sig: Signal::new(),
            wake: Signal::new(),
            check_mode: AtomicBool::new(false),
            run: Mutex::new(RunInfo::default()),
            deadline_hit: AtomicBool::new(false),
            last_ops: AtomicU64::new(0),
            ops_base: AtomicU64::new(0),
            fns: Mutex::new(HashMap::new()),
        }
    }

    pub fn is_loading(&self) -> bool {
        self.loading.load(Ordering::Relaxed)
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Clears the stop flag and signals of an earlier activation.
    pub fn reset_for_activation(&self) {
        self.stop.store(false, Ordering::SeqCst);
        self.stop_sig.clear();
        self.wake.clear();
        self.deadline_hit.store(false, Ordering::SeqCst);
    }

    pub fn set_check_mode(&self, on: bool) {
        self.check_mode.store(on, Ordering::SeqCst);
    }

    pub fn in_check(&self) -> bool {
        self.check_mode.load(Ordering::SeqCst)
    }

    /// The handler of `on(activate, ..)`, if declared.
    pub fn activation_handler(&self) -> Option<String> {
        lock(&self.decl)
            .events
            .iter()
            .find(|(e, _)| *e == EventSpec::Activate)
            .map(|(_, h)| h.clone())
    }

    /// Requests a stop: every runtime call and the progress callback fail
    /// from now on; blocking waits return at once.
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.stop_sig.raise();
        self.wake.raise();
    }

    /// Whether a script function `name` with `arity` parameters exists.
    pub fn has_fn(&self, name: &str, arity: usize) -> bool {
        lock(&self.fns)
            .get(name)
            .is_some_and(|v| v.contains(&arity))
    }

    /// Resets the per-run counters at the start of a run (or of loading).
    pub fn begin_run(&self, handler: &str, deadline: Option<(MonoTime, Duration)>) {
        self.deadline_hit.store(false, Ordering::SeqCst);
        self.last_ops.store(0, Ordering::Relaxed);
        self.ops_base.store(0, Ordering::Relaxed);
        let mut r = lock(&self.run);
        r.deadline = deadline.map(|d| d.0);
        r.deadline_len = deadline.map(|d| d.1).unwrap_or_default();
        r.handler = handler.to_string();
        r.pending_after.clear();
        r.pending_writes.clear();
        r.pending_records.clear();
        r.pending_emits.clear();
        r.pending_actions.clear();
        r.warned_blocking = false;
        r.deactivate = false;
    }

    /// Ends a run; returns its effects (`on(after(..))` calls, device
    /// variable writes, records), to be applied if the run commits.
    pub fn end_run(&self) -> RunEffects {
        let mut r = lock(&self.run);
        r.deadline = None;
        RunEffects {
            afters: std::mem::take(&mut r.pending_after),
            writes: std::mem::take(&mut r.pending_writes),
            records: std::mem::take(&mut r.pending_records),
            emits: std::mem::take(&mut r.pending_emits),
            actions: std::mem::take(&mut r.pending_actions),
            deactivate: std::mem::take(&mut r.deactivate),
        }
    }

    /// The declared events and handlers (`on(..)` at the top level).
    pub fn decl_events(&self) -> Vec<(EventSpec, String)> {
        lock(&self.decl).events.clone()
    }

    /// A warning in this script's log (also outside its runs).
    pub fn log_warn_now(&self, msg: &str) {
        self.log("warn", msg);
    }

    /// An error in this script's log (also outside its runs).
    pub fn log_error_now(&self, msg: &str) {
        self.log("error", msg);
    }

    /// Before a blocking call: warns (once per run) if the run has effects
    /// pending, since they take effect only when the handler returns, i.e.
    /// after this call.
    fn warn_pending_effects(&self, what: &str) {
        let pending = {
            let mut r = lock(&self.run);
            let p = !r.warned_blocking
                && (!r.pending_writes.is_empty()
                    || !r.pending_after.is_empty()
                    || !r.pending_emits.is_empty()
                    || !r.pending_actions.is_empty());
            if p {
                r.warned_blocking = true;
            }
            p.then(|| {
                r.pending_writes
                    .iter()
                    .map(|(n, _)| n.as_str())
                    .chain(r.pending_after.iter().map(|_| "on(after(..))"))
                    .chain(r.pending_emits.iter().map(|_| "emit(..)"))
                    .chain(r.pending_actions.iter().map(|_| "pump_run / pulse(..)"))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
        };
        if let Some(list) = pending {
            self.log(
                "warn",
                &format!(
                    "{what}() after {list} in the same handler: writes, timers and events take \
                     effect only when the handler returns, i.e. after {what}(); end the \
                     handler and continue with on(after(s), ..) instead"
                ),
            );
        }
    }

    fn check_stop(&self) -> RResult<()> {
        if self.stopped() {
            Err(terminated("script stopped"))
        } else {
            Ok(())
        }
    }

    /// The current run's deadline message, if it is exceeded.
    /// Not while the run is paused: the host suspends handler deadlines
    /// meanwhile and extends them by the length of the pause on resume.
    fn deadline_exceeded(&self) -> Option<String> {
        if self.env.paused.load(Ordering::SeqCst) {
            return None;
        }
        let r = lock(&self.run);
        let d = r.deadline?;
        (self.env.clock.now() >= d).then(|| {
            format!(
                "handler '{}' exceeded its deadline of {} s",
                r.handler,
                r.deadline_len.as_secs_f64()
            )
        })
    }

    fn check_deadline(&self) -> RResult<()> {
        if let Some(m) = self.deadline_exceeded() {
            self.deadline_hit.store(true, Ordering::SeqCst);
            return Err(terminated(m));
        }
        Ok(())
    }

    /// Entry check of runtime-only functions.
    fn runtime_call(&self, what: &str) -> RResult<()> {
        self.check_stop()?;
        if self.in_check() && !matches!(what, "now" | "wall_now" | "clock_confirmed") {
            return Err(rt(format!(
                "{what}() is not allowed in the activation check (it may only read variables)"
            )));
        }
        if self.is_loading() {
            return Err(rt(format!(
                "{what}() is not available at the top level (only in functions)"
            )));
        }
        self.check_deadline()
    }

    /// After a blocking call: a new budget, and stop / deadline checks.
    fn after_blocking(&self) -> RResult<()> {
        self.ops_base
            .store(self.last_ops.load(Ordering::Relaxed), Ordering::Relaxed);
        self.check_stop()?;
        self.check_deadline()
    }

    fn progress(&self, ops: u64) -> Option<Dynamic> {
        self.last_ops.store(ops, Ordering::Relaxed);
        if self.stopped() {
            return Some("script stopped".into());
        }
        let lim = &self.env.limits;
        let used = ops.saturating_sub(self.ops_base.load(Ordering::Relaxed));
        if used > lim.max_operations {
            return Some(
                format!(
                    "too many operations ({} without a blocking runtime call)",
                    lim.max_operations
                )
                .into(),
            );
        }
        None
    }

    fn hw(&self) -> RResult<&super::Hardware> {
        self.env
            .hardware
            .as_deref()
            .ok_or_else(|| rt("no hardware is attached to this runtime"))
    }

    fn log(&self, level: &str, msg: &str) {
        match level {
            "warn" => tracing::warn!(script = %self.name, "{msg}"),
            "error" => tracing::error!(script = %self.name, "{msg}"),
            _ => tracing::info!(script = %self.name, "{msg}"),
        }
        if level != "info" && !self.is_loading() {
            self.env.recorder.event(
                &self.name,
                events::SCRIPT_LOG,
                serde_json::json!({"script": self.name, "level": level, "message": msg}),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Handle types
// ---------------------------------------------------------------------------

/// A namespace of variables (`thermostat`, `hw`) or a group of device variables
/// (`hw.heater`, `hw.temp`) as seen by Rhai.
#[derive(Clone)]
pub(crate) struct NsHandle {
    ns: ImmutableString,
    ctx: Arc<ScriptCtx>,
}

/// The `state` and `persist` namespaces.
#[derive(Clone)]
pub(crate) struct StateHandle(Arc<ScriptCtx>, Kind);

const SAMPLED: [&str; 3] = ["internal", "external", "ir"];

/// Whether `hw.<s>` is a group of variables.
fn is_device_group(s: &str) -> bool {
    matches!(s, "temp" | "od") || RAW_RESOURCES.iter().any(|(n, _)| *n == s)
}

fn ns_get(h: &mut NsHandle, key: &str) -> RResult<Dynamic> {
    h.ctx.check_stop()?;
    let full = format!("{}.{key}", h.ns);
    if h.ns == DEVICE_NAMESPACE && is_device_group(key) {
        return Ok(Dynamic::from(NsHandle { ns: full.into(), ctx: h.ctx.clone() }));
    }
    if let Some(v) = pending_write(&h.ctx, &full) {
        return Ok(value_to_dynamic(&v));
    }
    let (v, updated) = h
        .ctx
        .env
        .store
        .get_entry(&full)
        .map_err(|e| rt(var_error(&e)))?;
    if h.ns == "hw.temp" && SAMPLED.contains(&key) && updated.is_none() {
        return Err(rt(format!(
            "'{full}' has no value yet (no successful sample)"
        )));
    }
    Ok(value_to_dynamic(&v))
}

fn ns_set(h: &mut NsHandle, key: &str, value: Dynamic) -> RResult<()> {
    h.ctx.check_stop()?;
    let full = format!("{}.{key}", h.ns);
    // `hw.heater.duty = x` makes Rhai write `hw.heater` back as well.
    if value.read_lock::<NsHandle>().is_some_and(|v| v.ns == full) {
        return Ok(());
    }
    if h.ctx.in_check() {
        return Err(rt(format!(
            "writing '{full}' is not allowed in the activation check (it may only read variables)"
        )));
    }
    if h.ctx.is_loading() {
        return Err(rt(format!(
            "writing '{full}' is not allowed at the top level (only in functions)"
        )));
    }
    let v = dynamic_to_value(&value.flatten_clone()).ok_or_else(|| {
        rt(format!(
            "'{full}': cannot store a {} in a device variable",
            type_name(&value)
        ))
    })?;
    // Checked now (errors at this line); applied when the run commits.
    let v = h
        .ctx
        .env
        .store
        .check_write(&full, v, crate::store::Writer::Script(&h.ctx.name))
        .map_err(|e| rt(var_error(&e)))?;
    let mut r = lock(&h.ctx.run);
    r.pending_writes.retain(|(n, _)| *n != full);
    r.pending_writes.push((full, v));
    Ok(())
}

/// The value this run has written to `full` (not yet committed), if any.
fn pending_write(c: &ScriptCtx, full: &str) -> Option<Value> {
    lock(&c.run)
        .pending_writes
        .iter()
        .find(|(n, _)| n == full)
        .map(|(_, v)| v.clone())
}

fn state_get(h: &mut StateHandle, key: &str) -> RResult<Dynamic> {
    h.0.check_stop()?;
    lock(&h.0.state).get(h.1, key).map_err(rt)
}

fn state_set(h: &mut StateHandle, key: &str, value: Dynamic) -> RResult<()> {
    h.0.check_stop()?;
    if h.0.in_check() {
        return Err(rt("state and persist cannot be changed in the activation check"));
    }
    lock(&h.0.state).set(h.1, key, value).map_err(rt)
}

// ---------------------------------------------------------------------------
// Declarations
// ---------------------------------------------------------------------------

fn meta_from_map(script: &str, name: &str, m: &Map, option: bool) -> Result<VarMeta, String> {
    let what = if option { "option" } else { "export" };
    if !is_identifier(name) {
        return Err(format!(
            "{what}(\"{name}\"): names must match [a-z][a-z0-9_]{{0,31}}"
        ));
    }
    let full = format!("{script}.{name}");
    let bad = |m: String| format!("{what} '{full}': {m}");
    for k in m.keys() {
        if ![
            "default",
            "unit",
            "min",
            "max",
            "writable",
            "record",
            "persist",
            "role",
            "description",
            "label",
            "group",
            "advanced",
            "choices",
            "step",
            "precision",
        ]
        .contains(&k.as_str())
        {
            return Err(bad(format!("unknown key '{k}'")));
        }
    }
    let get_bool = |k: &str, d: bool| -> Result<bool, String> {
        match m.get(k) {
            None => Ok(d),
            Some(v) => v.as_bool().map_err(|_| bad(format!("'{k}' must be a bool"))),
        }
    };
    let get_str = |k: &str| -> Result<Option<String>, String> {
        match m.get(k) {
            None => Ok(None),
            Some(v) if v.is_string() => Ok(Some(v.clone().into_string().unwrap_or_default())),
            Some(_) => Err(bad(format!("'{k}' must be a string"))),
        }
    };
    let get_num = |k: &str| -> Result<Option<f64>, String> {
        match m.get(k) {
            None => Ok(None),
            Some(v) => num(v)
                .filter(|x| x.is_finite())
                .map(Some)
                .ok_or_else(|| bad(format!("'{k}' must be a finite number"))),
        }
    };
    let role = match get_str("role")?.as_deref() {
        None => None,
        Some("temperature_setpoint") => Some(VarRole::TemperatureSetpoint),
        Some(r) => return Err(bad(format!("unknown role '{r}'"))),
    };
    let d = m
        .get("default")
        .ok_or_else(|| bad("'default' is required".into()))?;
    let mut default = dynamic_to_value(d).ok_or_else(|| {
        bad(format!(
            "'default' must be a float, int, bool or string, not a {}",
            type_name(d)
        ))
    })?;
    if role == Some(VarRole::TemperatureSetpoint) {
        if let Value::Int(i) = default {
            default = Value::Float(i as f64);
        }
    }
    let ty = default.var_type();
    let (min, max) = (get_num("min")?, get_num("max")?);
    if (min.is_some() || max.is_some()) && !matches!(ty, VarType::Float | VarType::Int) {
        return Err(bad("'min'/'max' are only allowed for numbers".into()));
    }
    let choices: Vec<Value> = match m.get("choices") {
        None => Vec::new(),
        Some(c) => {
            let arr = c
                .clone()
                .into_typed_array::<Dynamic>()
                .map_err(|_| bad("'choices' must be an array".into()))?;
            let mut out = Vec::new();
            for x in &arr {
                let v = dynamic_to_value(x)
                    .ok_or_else(|| bad("'choices' holds strings or ints".into()))?;
                if v.var_type() != ty || !matches!(ty, VarType::String | VarType::Int) {
                    return Err(bad(format!(
                        "'choices' must hold strings or ints of the variable's type, not {v}"
                    )));
                }
                out.push(v);
            }
            if out.is_empty() {
                return Err(bad("'choices' must not be empty".into()));
            }
            out
        }
    };
    let step = get_num("step")?;
    if step.is_some_and(|x| x <= 0.0) {
        return Err(bad("'step' must be positive".into()));
    }
    if (step.is_some() || m.contains_key("precision")) && !matches!(ty, VarType::Float | VarType::Int) {
        return Err(bad("'step'/'precision' are only allowed for numbers".into()));
    }
    let precision = match m.get("precision") {
        None => None,
        Some(v) => match v.as_int() {
            Ok(p) if (0..=9).contains(&p) => Some(p as u32),
            _ => return Err(bad("'precision' must be an integer 0..9".into())),
        },
    };
    let writable = get_bool("writable", option)?;
    if option && !writable {
        return Err(bad("options are always writable".into()));
    }
    Ok(VarMeta {
        name: VarName::from_parts(script, name).map_err(|e| bad(e.to_string()))?,
        kind: if option { VarKind::Option } else { VarKind::Exported },
        ty,
        unit: get_str("unit")?,
        min,
        max,
        default,
        writable,
        record: get_bool("record", false)?,
        persist: get_bool("persist", true)?,
        role,
        owner: Owner::Script(script.to_string()),
        description: get_str("description")?,
        label: get_str("label")?,
        group: get_str("group")?,
        advanced: get_bool("advanced", false)?,
        choices,
        step,
        precision,
    })
}

fn declare_var(ctx: &ScriptCtx, name: &str, meta: &Map, option: bool) -> RResult<()> {
    ctx.check_stop()?;
    let what = if option { "option" } else { "export" };
    if !ctx.is_loading() {
        return Err(rt(format!("{what}() is only allowed at the top level")));
    }
    let m = meta_from_map(&ctx.name, name, meta, option).map_err(rt)?;
    let mut d = lock(&ctx.decl);
    if d.vars.iter().any(|v| v.name == m.name) {
        return Err(rt(format!("'{}' is declared twice", m.name)));
    }
    d.vars.push(m);
    Ok(())
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

fn packages() -> &'static [Shared<Module>] {
    static P: OnceLock<Vec<Shared<Module>>> = OnceLock::new();
    P.get_or_init(|| {
        // The standard package minus time (scripts get time only through
        // `now()` / `wall_now()`) and blobs (not plain data).
        vec![
            CorePackage::new().as_shared_module(),
            LogicPackage::new().as_shared_module(),
            BitFieldPackage::new().as_shared_module(),
            BasicMathPackage::new().as_shared_module(),
            BasicArrayPackage::new().as_shared_module(),
            BasicMapPackage::new().as_shared_module(),
            MoreStringPackage::new().as_shared_module(),
        ]
    })
}

fn bands_of(a: &Array) -> RResult<Vec<Band>> {
    a.iter()
        .map(|b| {
            let s = b.clone().into_string().map_err(|t| {
                rt(format!("bands must be strings like \"nm510\", not {t}"))
            })?;
            s.parse::<Band>()
                .map_err(|_| rt(format!("unknown band '{s}'")))
        })
        .collect()
}

fn small_int(d: i64, what: &str) -> RResult<u8> {
    u8::try_from(d).map_err(|_| rt(format!("{what} = {d} out of range")))
}

fn register_api(engine: &mut Engine, ctx: &Arc<ScriptCtx>) {
    // ---- types and namespaces ----
    engine.register_type_with_name::<NsHandle>("Namespace");
    engine.register_type_with_name::<StateHandle>("State");
    engine.register_type_with_name::<EventSpec>("Event");
    engine.register_indexer_get_set(ns_get, ns_set);
    engine.register_indexer_get_set(state_get, state_set);

    let c = ctx.clone();
    #[allow(deprecated)] // `on_var` is "volatile", not deprecated (pinned rhai).
    engine.on_var(move |name, index, ectx| {
        if index > 0 {
            return Ok(None); // a local already resolved to a scope slot
        }
        let kind = match name {
            "state" => Some(Kind::Session),
            "persist" => Some(Kind::Persist),
            _ => None,
        };
        if kind.is_none() && !c.namespaces.contains(name) {
            return Ok(None);
        }
        if ectx.scope().contains(name) {
            return Ok(None); // shadowed by a local / top-level constant
        }
        let h = if let Some(kind) = kind {
            Dynamic::from(StateHandle(c.clone(), kind))
        } else {
            Dynamic::from(NsHandle {
                ns: name.into(),
                ctx: c.clone(),
            })
        };
        Ok(Some(h.into_shared()))
    });

    let c = ctx.clone();
    engine.on_progress(move |ops| c.progress(ops));
    let c = ctx.clone();
    engine.on_print(move |s| c.log("info", s));
    let c = ctx.clone();
    engine.on_debug(move |s, _, pos| c.log("info", &format!("{s} ({pos})")));

    // ---- declarations ----
    let c = ctx.clone();
    engine.register_fn("export", move |name: &str, meta: Map| {
        declare_var(&c, name, &meta, false)
    });
    let c = ctx.clone();
    engine.register_fn("option", move |name: &str, meta: Map| {
        declare_var(&c, name, &meta, true)
    });
    let c = ctx.clone();
    engine.register_fn("own", move |list: Array| -> RResult<()> {
        c.check_stop()?;
        if !c.is_loading() {
            return Err(rt("own() is only allowed at the top level"));
        }
        let mut d = lock(&c.decl);
        for x in list {
            let ns = x
                .into_string()
                .map_err(|t| rt(format!("own([...]) takes namespace names, not {t}")))?;
            if !RAW_RESOURCES.iter().any(|(n, _)| *n == ns) {
                return Err(rt(format!("own(): '{ns}' is not a raw resource namespace")));
            }
            if !d.owns.contains(&ns) {
                d.owns.push(ns);
            }
        }
        Ok(())
    });
    let c = ctx.clone();
    engine.register_fn("needs", move |list: Array| -> RResult<()> {
        c.check_stop()?;
        if !c.is_loading() {
            return Err(rt("needs() is only allowed at the top level"));
        }
        let mut d = lock(&c.decl);
        for x in list {
            let n = x
                .into_string()
                .map_err(|t| rt(format!("needs([...]) takes script names, not {t}")))?;
            if !is_identifier(&n) {
                return Err(rt(format!("needs(): '{n}' is not a script name")));
            }
            if n == c.name {
                return Err(rt("needs(): a script cannot need itself"));
            }
            if !d.needs.contains(&n) {
                d.needs.push(n);
            }
        }
        Ok(())
    });
    let c = ctx.clone();
    engine.register_fn("describe", move |m: Map| -> RResult<()> {
        c.check_stop()?;
        if !c.is_loading() {
            return Err(rt("describe() is only allowed at the top level"));
        }
        let mut d = lock(&c.decl);
        for (k, v) in &m {
            match k.as_str() {
                "title" | "description" => {
                    if !v.is_string() {
                        return Err(rt(format!("describe(): '{k}' must be a string")));
                    }
                    let s = v.clone().into_string().unwrap_or_default();
                    if k == "title" { d.title = Some(s) } else { d.description = Some(s) }
                }
                "standard" => {
                    d.standard = v
                        .as_bool()
                        .map_err(|_| rt("describe(): 'standard' must be a bool"))?;
                }
                other => return Err(rt(format!("describe(): unknown key '{other}'"))),
            }
        }
        Ok(())
    });
    let c = ctx.clone();
    engine.register_fn("every", move |p: Dynamic| -> RResult<EventSpec> {
        c.check_stop()?;
        let min = c.env.limits.min_period_s;
        match num(&p) {
            Some(x) if x.is_finite() && x >= min => Ok(EventSpec::Every(x)),
            _ => Err(rt(format!("every(p): p must be a number ≥ {min}, got {p}"))),
        }
    });
    let c = ctx.clone();
    engine.register_fn("after", move |d: Dynamic| -> RResult<EventSpec> {
        c.check_stop()?;
        match num(&d) {
            Some(x) if x.is_finite() && x >= 0.0 => Ok(EventSpec::After(x)),
            _ => Err(rt(format!("after(d): d must be a number ≥ 0, got {d}"))),
        }
    });
    let c = ctx.clone();
    engine.register_fn("event", move |full: &str| -> RResult<EventSpec> {
        c.check_stop()?;
        match full.split_once('.') {
            Some((src, name)) if is_identifier(src) && is_identifier(name) => {
                Ok(EventSpec::Event(full.to_string()))
            }
            _ => Err(rt(format!(
                "event(\"{full}\"): the full name \"<script>.<name>\" is expected"
            ))),
        }
    });
    fn emit(c: &ScriptCtx, what: &str, d: f64, name: &str) -> RResult<()> {
        c.runtime_call(what)?;
        if !is_identifier(name) {
            return Err(rt(format!(
                "{what}: event name '{name}' must match [a-z][a-z0-9_]{{0,31}}"
            )));
        }
        if RESERVED_EVENTS.contains(&name) {
            return Err(rt(format!("{what}: '{name}' is reserved for the runtime")));
        }
        if !(d.is_finite() && (0.0..=MAX_EMIT_DELAY_S).contains(&d)) {
            return Err(rt(format!(
                "emit_after(d, ..): d must be in [0, {MAX_EMIT_DELAY_S}], got {d}"
            )));
        }
        let mut r = lock(&c.run);
        if r.pending_emits.len() >= MAX_EMITS_PER_RUN {
            return Err(rt(format!("more than {MAX_EMITS_PER_RUN} events emitted in one run")));
        }
        let at = c.env.clock.now();
        r.pending_emits.push((format!("{}.{name}", c.name), d, at));
        Ok(())
    }
    let c = ctx.clone();
    engine.register_fn("emit", move |name: &str| emit(&c, "emit", 0.0, name));

    // ---- timed actions (HAL-timed; docs/controlscripts.md, "Timed actions") ----
    fn action(
        c: &ScriptCtx,
        what: &str,
        ns: &str,
        level: Option<Dynamic>,
        secs: Dynamic,
        opts: Option<Map>,
    ) -> RResult<()> {
        use chibio_api::hal::TimedAction;
        use chibio_api::ids::{Direction, PumpId};
        c.runtime_call(what)?;
        c.hw()?;
        let pump = what == "pump_run";
        let target: Option<TimedAction> = if pump {
            match ns {
                "pump1" => Some(PumpId::P1),
                "pump2" => Some(PumpId::P2),
                "pump3" => Some(PumpId::P3),
                "pump4" => Some(PumpId::P4),
                _ => None,
            }
            .map(|p| TimedAction::Pump { pump: p, direction: Direction::Forward })
        } else {
            let o: Option<Output> = match ns {
                "uv" => Some(Output::Uv),
                "laser" => Some(Output::Laser650),
                _ => ns
                    .strip_prefix("led_")
                    .filter(|l| l.len() == 1 && ("a"..="i").contains(l))
                    .and_then(|l| format!("LED{}", l.to_ascii_uppercase()).parse().ok()),
            };
            o.map(|o| TimedAction::Pulse { output: o, level: 0.0 })
        };
        let Some(mut act) = target else {
            let ok = if pump { "pump1..pump4" } else { "led_a..led_i, uv or laser" };
            return Err(rt(format!("{what}: '{ns}' is not a timed resource ({ok})")));
        };
        if c.env.store.owner_of(ns) != Some(c.owner.clone()) {
            return Err(rt(format!("{what}: '{ns}' is not owned by this script (own([\"{ns}\"]))")));
        }
        let var = if pump { format!("hw.{ns}.rate") } else { format!("hw.{ns}.level") };
        let cur = match pending_write(c, &var) {
            Some(v) => v,
            None => c.env.store.get(&var).map_err(|e| rt(var_error(&e)))?,
        };
        if cur.as_f64().is_some_and(|x| x != 0.0) {
            return Err(rt(format!(
                "{what}: {var} must be 0 (a timed action and the {} would fight over {ns})",
                if pump { "rate's PWM" } else { "level" }
            )));
        }
        let d = num(&secs)
            .filter(|d| d.is_finite() && *d > 0.0 && *d <= MAX_EMIT_DELAY_S)
            .ok_or_else(|| rt(format!("{what}: seconds must be a number in (0, 86400], got {secs}")))?;
        if let (TimedAction::Pulse { level: l, .. }, Some(v)) = (&mut act, &level) {
            *l = num(v)
                .filter(|x| x.is_finite() && *x > 0.0 && *x <= 1.0)
                .ok_or_else(|| rt(format!("pulse: level must be in (0, 1], got {v}")))?;
        }
        let mut done = None;
        for (k, v) in opts.unwrap_or_default() {
            match (k.as_str(), &mut act) {
                ("dir", TimedAction::Pump { direction, .. }) => {
                    *direction = match num(&v) {
                        Some(1.0) => Direction::Forward,
                        Some(-1.0) => Direction::Reverse,
                        _ => return Err(rt(format!("pump_run: dir must be 1 or -1, got {v}"))),
                    }
                }
                ("done", _) => {
                    let n = v.clone().into_string().map_err(|_| rt(format!("{what}: done must be a string")))?;
                    if !is_identifier(&n) || RESERVED_EVENTS.contains(&n.as_str()) {
                        return Err(rt(format!("{what}: '{n}' is not a valid event name")));
                    }
                    done = Some(n);
                }
                _ => return Err(rt(format!("{what}: unknown option '{k}'"))),
            }
        }
        let mut r = lock(&c.run);
        if r.pending_actions.len() + r.pending_emits.len() >= MAX_EMITS_PER_RUN {
            return Err(rt(format!("more than {MAX_EMITS_PER_RUN} events / actions in one run")));
        }
        r.pending_actions.push(ActionReq {
            ns: ns.to_string(),
            action: act,
            duration: Duration::from_secs_f64(d),
            done,
        });
        Ok(())
    }
    let c = ctx.clone();
    engine.register_fn("pump_run", move |ns: &str, s: Dynamic| action(&c, "pump_run", ns, None, s, None));
    let c = ctx.clone();
    engine.register_fn("pump_run", move |ns: &str, s: Dynamic, o: Map| {
        action(&c, "pump_run", ns, None, s, Some(o))
    });
    let c = ctx.clone();
    engine.register_fn("pulse", move |ns: &str, l: Dynamic, s: Dynamic| {
        action(&c, "pulse", ns, Some(l), s, None)
    });
    let c = ctx.clone();
    engine.register_fn("pulse", move |ns: &str, l: Dynamic, s: Dynamic, o: Map| {
        action(&c, "pulse", ns, Some(l), s, Some(o))
    });
    let c = ctx.clone();
    engine.register_fn("emit_after", move |d: Dynamic, name: &str| -> RResult<()> {
        let x = num(&d).ok_or_else(|| rt(format!("emit_after(d, ..): d must be a number, got {d}")))?;
        emit(&c, "emit_after", x, name)
    });
    let c = ctx.clone();
    engine.register_fn("on", move |ev: EventSpec, handler: &str| -> RResult<()> {
        c.check_stop()?;
        if c.is_loading() {
            let mut d = lock(&c.decl);
            if ev == EventSpec::Activate && d.events.iter().any(|(e, _)| *e == EventSpec::Activate) {
                return Err(rt("on(activate, ..) is declared twice"));
            }
            d.events.push((ev, handler.to_string()));
            return Ok(());
        }
        if c.in_check() {
            return Err(rt("on(..) is not allowed in the activation check"));
        }
        match ev {
            EventSpec::Activate => Err(rt("on(activate, ..) is only allowed at the top level")),
            EventSpec::Every(_) => Err(rt("on(every(..)) is only allowed at the top level")),
            EventSpec::Event(_) => Err(rt("on(event(..)) is only allowed at the top level")),
            EventSpec::After(d) => {
                if !c.has_fn(handler, 1) {
                    return Err(rt(format!(
                        "on(after(..), \"{handler}\"): no function {handler}(ev) with one parameter"
                    )));
                }
                let at = c.env.clock.now();
                lock(&c.run).pending_after.push((handler.to_string(), d, at));
                Ok(())
            }
        }
    });

    // ---- logging (also allowed at the top level) ----
    for (f, level) in [("log", "info"), ("log_warn", "warn"), ("log_error", "error")] {
        let c = ctx.clone();
        engine.register_fn(f, move |msg: Dynamic| -> RResult<()> {
            c.check_stop()?;
            c.log(level, &msg.to_string());
            Ok(())
        });
    }

    // ---- time ----
    // There is no `sleep`: a handler that must wait ends and continues in
    // another handler (`on(after(s), "next")`). Rhai's core package has a
    // `sleep` (a real thread sleep) with exact `f64` / `i64` signatures; these
    // replace it with an error.
    fn no_sleep(c: &ScriptCtx) -> RResult<()> {
        c.check_stop()?;
        Err(rt(
            "sleep() is not available: end the handler and continue with \
             on(after(s), \"next_handler\") (state carries the data)",
        ))
    }
    let c = ctx.clone();
    engine.register_fn("sleep", move |_s: f64| no_sleep(&c));
    let c = ctx.clone();
    engine.register_fn("sleep", move |_s: i64| no_sleep(&c));
    #[cfg(test)]
    {
        // Tests only: a blocking call of `secs` (stands in for a long
        // measurement in deadline / stop tests).
        fn test_block(c: &ScriptCtx, secs: f64) -> RResult<()> {
            c.runtime_call("test_block")?;
            let clock = &c.env.clock;
            let end = clock.now() + Duration::from_secs_f64(secs);
            loop {
                // While paused the deadline is suspended (and moves on resume):
                // look again every second then.
                let paused = c.env.paused.load(Ordering::SeqCst);
                let deadline = lock(&c.run).deadline.filter(|_| !paused);
                let mut target = deadline.map_or(end, |d| d.min(end));
                if paused {
                    target = target.min(clock.now() + Duration::from_secs(1));
                }
                let outcome = clock.wait_until(Some(target), Some(&c.stop_sig));
                if outcome == WaitOutcome::Signalled {
                    return Err(terminated("script stopped"));
                }
                c.after_blocking()?;
                if clock.now() >= end {
                    return Ok(());
                }
            }
        }
        let c = ctx.clone();
        engine.register_fn("test_block", move |s: f64| test_block(&c, s));
    }
    let c = ctx.clone();
    engine.register_fn("now", move || -> RResult<f64> {
        c.runtime_call("now")?;
        Ok(c.env.timeline.exp_now())
    });
    let c = ctx.clone();
    engine.register_fn("deactivate", move || -> RResult<()> {
        c.runtime_call("deactivate")?;
        // Takes effect when the run commits (its `state` first).
        lock(&c.run).deactivate = true;
        Ok(())
    });
    let c = ctx.clone();
    engine.register_fn("wall_now", move || -> RResult<i64> {
        c.runtime_call("wall_now")?;
        Ok(c.env.clock.wall().0)
    });
    let c = ctx.clone();
    engine.register_fn("clock_confirmed", move || -> RResult<bool> {
        c.runtime_call("clock_confirmed")?;
        Ok((c.env.clock_confirmed)())
    });
    engine.register_fn("clamp", |x: Dynamic, lo: Dynamic, hi: Dynamic| -> RResult<f64> {
        match (num(&x), num(&lo), num(&hi)) {
            (Some(x), Some(lo), Some(hi)) if lo <= hi => Ok(x.clamp(lo, hi)),
            _ => Err(rt(format!("clamp({x}, {lo}, {hi}): numbers with lo ≤ hi expected"))),
        }
    });

    // ---- measurements ----
    let c = ctx.clone();
    engine.register_fn("measure_od_raw", move |n: i64| -> RResult<f64> {
        c.runtime_call("measure_od_raw")?;
        let hw = c.hw()?;
        c.warn_pending_effects("measure_od_raw");
        let n = u32::try_from(n).map_err(|_| rt(format!("measure_od_raw: n = {n} not in 1..=16")))?;
        let r = hw.measure.measure_od_raw(n);
        c.after_blocking()?;
        r.map_err(|e| hal_error("measure_od_raw", &e))
    });
    let c = ctx.clone();
    engine.register_fn("measure_od_readings", move |n: i64| -> RResult<Array> {
        c.runtime_call("measure_od_readings")?;
        let hw = c.hw()?;
        c.warn_pending_effects("measure_od_readings");
        let n = u32::try_from(n)
            .map_err(|_| rt(format!("measure_od_readings: n = {n} not in 1..=16")))?;
        let r = hw.measure.measure_od_readings(n);
        c.after_blocking()?;
        r.map(|v| v.into_iter().map(Dynamic::from_float).collect())
            .map_err(|e| hal_error("measure_od_readings", &e))
    });
    fn spectrum(
        c: &ScriptCtx,
        bands: Array,
        gain: i64,
        steps: i64,
        illum: Option<Map>,
    ) -> RResult<Map> {
        c.runtime_call("measure_spectrum")?;
        let hw = c.hw()?;
        c.warn_pending_effects("measure_spectrum");
        let bands = bands_of(&bands)?;
        let mut levels = Vec::new();
        for (k, v) in illum.unwrap_or_default() {
            let o: Output = k
                .parse()
                .map_err(|_| rt(format!("unknown illumination output '{k}'")))?;
            let l = num(&v).ok_or_else(|| rt(format!("illumination {k}: a number expected")))?;
            levels.push(OutputLevel::new(o, l));
        }
        let r = hw.measure.measure_spectrum(
            &bands,
            small_int(gain, "gain")?,
            small_int(steps, "steps")?,
            &levels,
        );
        c.after_blocking()?;
        let s = r.map_err(|e| hal_error("measure_spectrum", &e))?;
        let mut m = Map::new();
        for b in bands {
            m.insert(
                b.name().into(),
                Dynamic::from_int(i64::from(s.get(b).unwrap_or(0))),
            );
        }
        Ok(m)
    }
    let c = ctx.clone();
    engine.register_fn("measure_spectrum", move |b: Array, g: i64, s: i64| {
        spectrum(&c, b, g, s, None)
    });
    let c = ctx.clone();
    engine.register_fn(
        "measure_spectrum",
        move |b: Array, g: i64, s: i64, i: Map| spectrum(&c, b, g, s, Some(i)),
    );
    fn fp(c: &ScriptCtx, led: &str, bands: Array, gain: i64, level: Option<Dynamic>) -> RResult<Map> {
        c.runtime_call("measure_fp")?;
        let hw = c.hw()?;
        c.warn_pending_effects("measure_fp");
        let o: Output = led
            .parse()
            .map_err(|_| rt(format!("measure_fp: unknown LED '{led}'")))?;
        let level = match level {
            None => None,
            Some(l) => Some(num(&l).ok_or_else(|| rt("measure_fp: level must be a number"))?),
        };
        let r = hw
            .measure
            .measure_fp(o, &bands_of(&bands)?, small_int(gain, "gain")?, level);
        c.after_blocking()?;
        let f = r.map_err(|e| hal_error("measure_fp", &e))?;
        let mut m = Map::new();
        m.insert("base".into(), Dynamic::from_float(f.base));
        m.insert(
            "emit".into(),
            Dynamic::from_array(f.emit.into_iter().map(Dynamic::from_float).collect()),
        );
        Ok(m)
    }
    let c = ctx.clone();
    engine.register_fn("measure_fp", move |led: &str, b: Array, g: i64| {
        fp(&c, led, b, g, None)
    });
    let c = ctx.clone();
    engine.register_fn("measure_fp", move |led: &str, b: Array, g: i64, l: Dynamic| {
        fp(&c, led, b, g, Some(l))
    });
    let c = ctx.clone();
    engine.register_fn("read_temperatures", move || -> RResult<Map> {
        c.runtime_call("read_temperatures")?;
        let hw = c.hw()?;
        c.warn_pending_effects("read_temperatures");
        let r = hw.adapters.read_temperatures();
        c.after_blocking()?;
        let t = r.map_err(|e| hal_error("read_temperatures", &e))?;
        let mut m = Map::new();
        for (k, v) in [("internal", t.internal), ("external", t.external), ("ir", t.ir)] {
            m.insert(k.into(), v.map(Dynamic::from_float).unwrap_or(Dynamic::UNIT));
        }
        m.insert("ir_glitch".into(), Dynamic::from_bool(t.ir_glitch));
        Ok(m)
    });

    // ---- records ----
    let c = ctx.clone();
    engine.register_fn("record", move |values: Map| -> RResult<()> {
        c.runtime_call("record")?;
        let mut out = BTreeMap::new();
        for (k, v) in values {
            if !is_identifier(&k) {
                return Err(rt(format!("record(): key '{k}' must match [a-z][a-z0-9_]{{0,31}}")));
            }
            let val = dynamic_to_value(&v.flatten_clone())
                .filter(|x| !matches!(x, Value::Float(f) if !f.is_finite()))
                .ok_or_else(|| {
                    rt(format!(
                        "record(): '{k}' must be a finite number, bool or string, not {}",
                        type_name(&v)
                    ))
                })?;
            out.insert(format!("{}.{k}", c.name), val);
        }
        // Written when the run commits (a failed run records nothing).
        lock(&c.run).pending_records.push(out);
        Ok(())
    });
}

/// Words Rhai reserves for future use that scripts may use as names.
const FREED_WORDS: &[&str] = &[
    "default", "go", "goto", "use", "case", "async", "await", "yield", "public", "protected",
    "package", "super", "var", "spawn", "thread", "sync", "shared", "static", "new", "match",
    "with", "module", "void", "null", "nil",
];

fn build_engine(ctx: &Arc<ScriptCtx>) -> Engine {
    let mut engine = Engine::new_raw();
    for m in packages() {
        engine.register_global_module(m.clone());
    }
    // No file access: `import` resolves nothing; no `eval`.
    engine.set_module_resolver(rhai::module_resolvers::DummyModuleResolver::new());
    engine.disable_symbol("eval");
    // `export` is a Rhai keyword and `default` (also `go`, `match`, …) are
    // reserved for future use; the script API needs them as plain names
    // (`export(name, #{ default: … })`). Modules are disabled, so map them
    // to identifiers in the tokenizer (needs rhai's `internals` feature).
    #[allow(deprecated)] // "volatile", not deprecated (pinned rhai).
    engine.on_parse_token(|token, _, _| match token {
        rhai::Token::Export => rhai::Token::Identifier(Box::new("export".into())),
        rhai::Token::Reserved(s) if FREED_WORDS.contains(&s.as_str()) => {
            rhai::Token::Identifier(s)
        }
        t => t,
    });
    let lim = &ctx.env.limits;
    engine.set_max_operations(0); // our own per-stretch accounting (progress)
    engine.set_max_call_levels(lim.max_call_depth);
    engine.set_max_string_size(lim.max_string_len);
    engine.set_max_array_size(lim.max_collection_len);
    engine.set_max_map_size(lim.max_collection_len);
    register_api(&mut engine, ctx);
    // `on(activate, "handler")`: the bare word `activate`.
    let mut m = Module::new();
    m.set_var("activate", EventSpec::Activate);
    engine.register_global_module(m.into());
    engine
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// A script error: message and source position.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScriptError {
    pub message: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

impl std::fmt::Display for ScriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.line, self.column) {
            (Some(l), Some(c)) => write!(f, "{} (line {l}, column {c})", self.message),
            (Some(l), None) => write!(f, "{} (line {l})", self.message),
            _ => f.write_str(&self.message),
        }
    }
}

impl ScriptError {
    pub fn plain(message: impl Into<String>) -> Self {
        ScriptError {
            message: message.into(),
            line: None,
            column: None,
        }
    }

    pub fn from_rhai(e: &EvalAltResult) -> Self {
        let mut e = e;
        let mut pos = e.position();
        let mut in_fn: Option<String> = None;
        while let EvalAltResult::ErrorInFunctionCall(name, _, inner, p) = e {
            if in_fn.is_none() && !name.starts_with("get$") && !name.starts_with("set$") {
                in_fn = Some(name.clone());
            }
            if !p.is_none() {
                pos = *p;
            }
            e = inner;
            if !e.position().is_none() {
                pos = e.position();
            }
        }
        let message = match e {
            EvalAltResult::ErrorRuntime(d, _) | EvalAltResult::ErrorTerminated(d, _) => {
                d.to_string()
            }
            other => {
                let mut s = other.to_string();
                if let Some(i) = s.rfind(" (line ") {
                    s.truncate(i);
                }
                s
            }
        };
        ScriptError {
            message,
            line: pos.line().map(|l| l as u32),
            column: pos.position().map(|c| c as u32),
        }
    }

    pub fn from_panic(p: Box<dyn std::any::Any + Send>) -> Self {
        let msg = p
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| p.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".into());
        ScriptError::plain(format!("internal error (panic in a native function): {msg}"))
    }
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

/// A loaded script, ready to run handlers.
pub(crate) struct Compiled {
    pub ctx: Arc<ScriptCtx>,
    pub engine: Engine,
    /// `const NAME = NAME;` for every constant, plus all functions.
    pub run_ast: AST,
    /// The top-level constants.
    pub scope: Scope<'static>,
    pub decl: Declarations,
}

impl Compiled {
    /// Calls `handler(ev)`. Panics are caught.
    pub fn call(&mut self, handler: &str, ev: Map) -> Result<(), ScriptError> {
        let opts = rhai::CallFnOptions::new()
            .eval_ast(true)
            .rewind_scope(true);
        let (engine, scope, ast) = (&self.engine, &mut self.scope, &self.run_ast);
        match catch_unwind(AssertUnwindSafe(|| {
            engine.call_fn_with_options::<Dynamic>(opts, scope, ast, handler, (Dynamic::from_map(ev),))
        })) {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => Err(ScriptError::from_rhai(&e)),
            Err(p) => Err(ScriptError::from_panic(p)),
        }
    }
}

/// Loads (compiles and runs the top level of) script `name`.
/// `namespaces` are the names the resolver turns into device namespaces.
pub(crate) fn load(
    name: &str,
    source: &str,
    env: &Arc<Env>,
    namespaces: &Arc<HashSet<String>>,
) -> Result<Compiled, ScriptError> {
    if !chibio_api::data::is_valid_script_name(name) {
        return Err(ScriptError::plain(format!(
            "invalid script name '{name}' (must match [a-z][a-z0-9_]{{0,31}} and not be a reserved namespace)"
        )));
    }
    let ctx = Arc::new(ScriptCtx::new(name, env.clone(), namespaces.clone()));
    let mut engine = build_engine(&ctx);
    let ast = engine.compile(source).map_err(|e| {
        let p = e.position();
        ScriptError {
            message: format!("syntax error: {}", e.err_type()),
            line: p.line().map(|l| l as u32),
            column: p.position().map(|c| c as u32),
        }
    })?;
    {
        let mut fns = lock(&ctx.fns);
        for f in ast.iter_functions() {
            fns.entry(f.name.to_string()).or_default().push(f.params.len());
        }
    }
    let mut scope = Scope::new();
    ctx.begin_run("<top level>", None);
    match catch_unwind(AssertUnwindSafe(|| engine.run_ast_with_scope(&mut scope, &ast))) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(ScriptError::from_rhai(&e)),
        Err(p) => return Err(ScriptError::from_panic(p)),
    }
    let lets: Vec<String> = scope
        .iter_raw()
        .filter(|(_, is_const, _)| !is_const)
        .map(|(n, _, _)| n.to_string())
        .collect();
    if !lets.is_empty() {
        return Err(ScriptError::plain(format!(
            "top-level `let` is not allowed ({}): values there would not persist; \
             use `state.x = …` or `const`",
            lets.join(", ")
        )));
    }
    let decl = lock(&ctx.decl).clone();
    for (_, h) in &decl.events {
        if !ctx.has_fn(h, 1) {
            let msg = if lock(&ctx.fns).contains_key(h) {
                format!("handler '{h}' must take exactly one parameter (ev)")
            } else {
                format!("handler '{h}' named in on(..) does not exist")
            };
            return Err(ScriptError::plain(msg));
        }
    }
    if decl.owns.iter().any(|n| n == "led_v") {
        for need in ["led_b", "led_i"] {
            if !decl.owns.iter().any(|n| n == need) {
                return Err(ScriptError::plain(format!(
                    "owning 'led_v' requires owning '{need}' as well"
                )));
            }
        }
    }
    // Constants: global module (helpers) + re-declaration per call (global::).
    let mut consts = Module::new();
    let mut src = String::new();
    for (n, _, v) in scope.iter_raw() {
        consts.set_var(n, v.clone());
        src.push_str(&format!("const {n} = {n};\n"));
    }
    engine.register_global_module(consts.into());
    let cast = engine
        .compile(&src)
        .map_err(|e| ScriptError::plain(format!("internal error compiling constants: {e}")))?;
    let run_ast = cast.merge(&ast.clone_functions_only());
    lock(&ctx.state).finish_loading();
    ctx.loading.store(false, Ordering::SeqCst);
    Ok(Compiled {
        ctx,
        engine,
        run_ast,
        scope,
        decl,
    })
}
