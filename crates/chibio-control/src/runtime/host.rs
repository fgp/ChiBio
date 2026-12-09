//! [`ScriptHost`]: the scripts of one reactor run, their threads and the
//! deadline monitor (REFACTORING.md §5.4.4–§5.4.7; docs/SCRIPTING.md §3,
//! §6–§8).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use chibio_api::RAW_RESOURCES;
use chibio_api::control::{
    ControlError, ControlResult, HandlerRun, ScriptErrorInfo, ScriptState, ScriptStatus,
};
use chibio_api::data::{PersistedScriptState, TimerState, events};
use chibio_api::vars::{Owner, Value, VarMeta, VarName};
use chibio_clock::Signal;
use rhai::{Dynamic, Map};
use sha2::{Digest, Sha256};

use super::engine::{Compiled, Declarations, EventSpec, ScriptCtx, ScriptError, load, var_error};
use super::timers::{EPS, Fire, Timers};
use super::{Env, RuntimeEnv};
use crate::store::Writer;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// Lock order of this module (CONCURRENCY-REVIEW.md §2.2):
//
//     ScriptHost.op < ScriptHost.inner < Slot.status < Slot.timers
//                   < { ctx.state, Timeline.base < clock }
//
// `status` may be held while taking `timers`, never the reverse. `timers` may
// be held while taking `ctx.state` (a handler's commit and its `after` timers,
// and `snapshot`, are one critical section) and `Timeline.base` (so a time
// shift can hold every `timers` lock). `Slot.phase` is taken alone. Script and
// monitor threads never take `op` or `inner`.

/// A validated script.
#[derive(Clone, Debug, PartialEq)]
pub struct ScriptInfo {
    pub name: String,
    /// SHA-256 (lowercase hex) of the source.
    pub sha256: String,
    pub decl: Declarations,
}

/// Saved runtime state: what a checkpoint holds for the scripts, and what
/// [`ScriptHost::start`] restores.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RestoreData {
    /// Committed `state` per script.
    pub states: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
    /// Timers per script (experiment time).
    pub timers: BTreeMap<String, Vec<TimerState>>,
    /// Scripts that are `Failed` (they are not started again).
    pub failed: BTreeMap<String, String>,
    /// Variable values to restore (persisted exports, options, desired
    /// outputs), written after ownership is taken. Unknown / invalid ones are
    /// skipped with a warning.
    pub values: BTreeMap<VarName, Value>,
}

impl RestoreData {
    /// Script health in the checkpoint format.
    pub fn persisted_scripts(&self, names: &[String]) -> BTreeMap<String, PersistedScriptState> {
        names
            .iter()
            .map(|n| {
                let s = match self.failed.get(n) {
                    Some(e) => PersistedScriptState::Failed { error: e.clone() },
                    None => PersistedScriptState::Active,
                };
                (n.clone(), s)
            })
            .collect()
    }
}

/// Options of [`ScriptHost::start`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StartOptions {
    /// Experiment time now (s).
    pub t_exp: f64,
    /// The run's `initial_values` (first start); validated, an error aborts
    /// the start.
    pub initial_values: BTreeMap<VarName, Value>,
    /// Restore (stop/start within an experiment, or resume after a restart).
    pub restore: Option<RestoreData>,
    /// The resume happened while the clock was unconfirmed: the first run of
    /// every handler gets `ev.dt_reliable = false` and `ev.missed = 0` (§5.5).
    pub clock_unconfirmed: bool,
}

struct SlotStatus {
    state: ScriptState,
    last_run: Option<HandlerRun>,
    consecutive: u32,
    last_error: Option<ScriptErrorInfo>,
    failed: Option<String>,
}

/// One script of the current run (shared by host, thread and monitor).
struct Slot {
    info: ScriptInfo,
    ctx: Arc<ScriptCtx>,
    /// Lock order: `status` may be held while taking `timers`, never the
    /// reverse (an AB-BA deadlock froze the reactor process otherwise).
    /// `ctx.state` and `Timeline.base` may be taken while holding it.
    timers: Mutex<Timers>,
    status: Mutex<SlotStatus>,
    /// What the script thread is doing, for the monitor's liveness check
    /// (REVIEW.md D3). Taken alone, never with another lock held.
    phase: Mutex<Phase>,
}

/// The script thread's phase, with the monotonic time it began.
#[derive(Clone, Copy, Debug)]
enum Phase {
    /// Between handlers: must not last longer than [`STALL`].
    Busy(chibio_clock::MonoTime),
    /// In a handler: the handler deadline applies.
    Handler,
    /// Waiting for a timer due at this time (`None`: for an event, a resume
    /// or a stop): must wake within [`STALL`] after it.
    Waiting(Option<chibio_clock::MonoTime>),
    /// The thread ended.
    Ended,
}

/// How long a script thread may be busy outside a handler, or late for a
/// timer, before the monitor fails the script: its outputs would otherwise
/// stay renewed by the adapters with nobody controlling them.
const STALL: Duration = Duration::from_secs(30);

/// Most named events queued for one script; on overflow the oldest is
/// dropped with a warning (docs/EVENTS.md §4).
const MAX_QUEUED_EVENTS: usize = 1000;

impl Slot {
    fn set_phase(&self, p: Phase, monitor: &Monitor) {
        *lock(&self.phase) = p;
        monitor.sig.raise();
    }
}

/// Marks the phase `Ended` when the script thread exits, also on a panic.
struct EndGuard<'a>(&'a Slot, &'a Monitor);

impl Drop for EndGuard<'_> {
    fn drop(&mut self) {
        self.0.set_phase(Phase::Ended, self.1);
    }
}

impl Slot {
    fn failed(&self) -> bool {
        lock(&self.status).failed.is_some()
    }
}

struct Monitor {
    sig: Signal,
    stop: AtomicBool,
}

#[derive(Default)]
struct Inner {
    loaded: Vec<(ScriptInfo, String)>,
    slots: Vec<Arc<Slot>>,
    threads: Vec<JoinHandle<()>>,
    monitor: Option<(Arc<Monitor>, JoinHandle<()>)>,
    running: bool,
    /// What this host declared in the store, per script namespace.
    declared: HashMap<String, Vec<VarMeta>>,
    /// The completion poller's stop flag and wake signal (with hardware).
    poller: Option<(Arc<AtomicBool>, Signal)>,
}

/// The script runtime of one reactor. See the module docs.
///
/// All methods take `&self`, are quick (except `stop`, which waits for the
/// threads to unwind) and never wait for a handler.
pub struct ScriptHost {
    env: Arc<Env>,
    /// Serialises `start` and `stop` (which joins threads without holding
    /// `inner`): a `start` cannot interleave with a `stop` in progress, so the
    /// stop cannot release the new run's ownership (owner key = script name).
    op: Mutex<()>,
    inner: Mutex<Inner>,
    /// When the current pause began (`None`: not paused).
    paused_at: Mutex<Option<chibio_clock::MonoTime>>,
    /// Tests: fail the n-th (0-based) thread spawn of the next `start`.
    #[cfg(test)]
    pub(super) fail_spawn: Mutex<Option<usize>>,
}

fn script_err(name: &str, e: impl std::fmt::Display) -> ControlError {
    ControlError::Script {
        script: name.to_string(),
        message: e.to_string(),
    }
}

fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

fn namespaces(names: &[String]) -> Arc<HashSet<String>> {
    let mut s: HashSet<String> = RAW_RESOURCES.iter().map(|(n, _)| n.to_string()).collect();
    for n in ["temp", "od", "device"] {
        s.insert(n.to_string());
    }
    s.extend(names.iter().cloned());
    Arc::new(s)
}

impl ScriptHost {
    pub fn new(env: RuntimeEnv) -> ScriptHost {
        ScriptHost {
            env: Env::new(env),
            op: Mutex::new(()),
            inner: Mutex::new(Inner::default()),
            paused_at: Mutex::new(None),
            #[cfg(test)]
            fail_spawn: Mutex::new(None),
        }
    }

    fn spawn_thread(
        &self,
        name: String,
        f: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<JoinHandle<()>> {
        #[cfg(test)]
        {
            let mut n = lock(&self.fail_spawn);
            match n.as_mut() {
                Some(0) => {
                    *n = None;
                    return Err(std::io::Error::other("injected spawn failure"));
                }
                Some(k) => *k -= 1,
                None => {}
            }
        }
        std::thread::Builder::new().name(name).spawn(f)
    }

    fn compile_all(
        &self,
        scripts: &[(String, String)],
    ) -> ControlResult<Vec<(ScriptInfo, Compiled)>> {
        let names: Vec<String> = scripts.iter().map(|(n, _)| n.clone()).collect();
        let ns = namespaces(&names);
        let mut out: Vec<(ScriptInfo, Compiled)> = Vec::new();
        let mut owners: BTreeMap<String, String> = BTreeMap::new();
        for (name, src) in scripts {
            if out.iter().any(|(i, _)| &i.name == name) {
                return Err(script_err(name, "attached twice"));
            }
            let c = load(name, src, &self.env, &ns).map_err(|e| script_err(name, e))?;
            for o in &c.decl.owns {
                if let Some(prev) = owners.insert(o.clone(), name.clone()) {
                    return Err(script_err(
                        name,
                        format!("'{o}' is already owned by script '{prev}'"),
                    ));
                }
            }
            let info = ScriptInfo {
                name: name.clone(),
                sha256: sha256_hex(src),
                decl: c.decl.clone(),
            };
            out.push((info, c));
        }
        Ok(out)
    }

    /// Loads every script (top level) and checks ownership conflicts, without
    /// side effects. `scripts`: `(name, source)`.
    pub fn validate(&self, scripts: &[(String, String)]) -> ControlResult<Vec<ScriptInfo>> {
        Ok(self
            .compile_all(scripts)?
            .into_iter()
            .map(|(i, _)| i)
            .collect())
    }

    /// Validates and keeps the scripts for the next [`start`](Self::start).
    /// Not while running (`InvalidState`). Replaces scripts loaded earlier.
    pub fn load(&self, scripts: &[(String, String)]) -> ControlResult<Vec<ScriptInfo>> {
        let infos = self.validate(scripts)?;
        let mut g = lock(&self.inner);
        if g.running {
            return Err(ControlError::InvalidState {
                message: "scripts cannot be replaced while running".into(),
            });
        }
        g.loaded = infos
            .iter()
            .cloned()
            .zip(scripts.iter().map(|(_, s)| s.clone()))
            .collect();
        g.slots.clear();
        Ok(infos)
    }

    /// The loaded scripts.
    pub fn scripts(&self) -> Vec<ScriptInfo> {
        lock(&self.inner).loaded.iter().map(|(i, _)| i.clone()).collect()
    }

    /// Whether a run is active.
    pub fn is_running(&self) -> bool {
        lock(&self.inner).running
    }

    /// Starts the loaded scripts (REFACTORING.md §5.4.7): the top levels run
    /// again; exports and options are declared in the store; ownership is
    /// taken (`manual` yields; another owner is an error); initial and
    /// restored values are written; `state` and timers are restored; then the
    /// threads start and due handlers run (every `every` handler at once on a
    /// first start). Scripts listed as failed in `restore` stay `Failed`.
    pub fn start(&self, opts: StartOptions) -> ControlResult<()> {
        let _op = lock(&self.op);
        let mut g = lock(&self.inner);
        if g.running {
            return Err(ControlError::InvalidState {
                message: "already running".into(),
            });
        }
        let sources: Vec<(String, String)> = g
            .loaded
            .iter()
            .map(|(i, s)| (i.name.clone(), s.clone()))
            .collect();
        let compiled = self.compile_all(&sources)?;
        let restore = opts.restore.clone().unwrap_or_default();
        let env = &self.env;
        let store = &env.store;

        // Variables.
        for (info, _) in &compiled {
            if g.declared.get(&info.name) != Some(&info.decl.vars) {
                store
                    .remove_namespace(&info.name)
                    .map_err(|e| script_err(&info.name, e))?;
                store
                    .declare_many(info.decl.vars.clone())
                    .map_err(|e| script_err(&info.name, var_error(&e)))?;
                g.declared.insert(info.name.clone(), info.decl.vars.clone());
            }
        }

        // Ownership (all or nothing).
        let active: Vec<&(ScriptInfo, Compiled)> = compiled
            .iter()
            .filter(|(i, _)| !restore.failed.contains_key(&i.name))
            .collect();
        let release = |upto: usize| {
            for (i, _) in active.iter().take(upto) {
                store.release_all(&Owner::Script(i.name.clone()));
            }
        };
        for (k, (info, _)) in active.iter().enumerate() {
            let owns: Vec<&str> = info.decl.owns.iter().map(String::as_str).collect();
            if owns.is_empty() {
                continue;
            }
            if let Err(e) = store.claim(&owns, &Owner::Script(info.name.clone())) {
                release(k);
                return Err(match e {
                    ControlError::Script { .. } => e,
                    e => script_err(&info.name, var_error(&e)),
                });
            }
        }

        // Values: initial (strict), then restored (lenient).
        for (n, v) in &opts.initial_values {
            if let Err(e) = store.write(n.as_str(), v.clone(), Writer::Runtime) {
                release(active.len());
                return Err(ControlError::InvalidArgument {
                    message: format!("initial value of {n}: {}", var_error(&e)),
                });
            }
        }
        for n in store.restore(&restore.values) {
            tracing::warn!(variable = %n, "restored value skipped (unknown or invalid)");
        }

        // State, timers, slots.
        env.timeline.set(opts.t_exp);
        env.paused.store(false, Ordering::SeqCst);
        *lock(&self.paused_at) = None;
        let now = opts.t_exp;
        let mut slots = Vec::new();
        let mut runnable = Vec::new();
        for (info, c) in compiled {
            let name = info.name.clone();
            if let Some(saved) = restore.states.get(&name) {
                for (field, why) in lock(&c.ctx.state).restore(saved) {
                    tracing::warn!(script = %name, field = %field, "state field dropped: {why}");
                    env.recorder.event(
                        "runtime",
                        events::STATE_FIELD_DROPPED,
                        serde_json::json!({"script": name, "field": field, "reason": why}),
                    );
                }
            }
            let timers = build_timers(&c, restore.timers.get(&name), now, opts.clock_unconfirmed);
            let failed = restore.failed.get(&name).cloned();
            let slot = Arc::new(Slot {
                info,
                ctx: c.ctx.clone(),
                timers: Mutex::new(timers),
                phase: Mutex::new(Phase::Waiting(None)),
                status: Mutex::new(SlotStatus {
                    state: match &failed {
                        Some(e) => ScriptState::Failed { error: e.clone() },
                        None => ScriptState::Idle,
                    },
                    last_run: None,
                    consecutive: 0,
                    last_error: None,
                    failed: failed.clone(),
                }),
            });
            if failed.is_none() {
                env.health.set_healthy(&slot.ctx.owner, true);
                runnable.push((slot.clone(), c));
            }
            slots.push(slot);
        }

        // Threads.
        let monitor = Arc::new(Monitor {
            sig: Signal::new(),
            stop: AtomicBool::new(false),
        });
        // Threads register as clock participants before `start` returns (so
        // a virtual-time driver never sees them missing).
        let (reg_tx, reg_rx) = std::sync::mpsc::channel::<()>();
        let mut spawned = 0;
        let mut threads = Vec::new();
        let mut mh = None;
        let mut spawn_err = None;
        let all = Arc::new(slots.clone());
        for (slot, c) in runnable {
            let (env, m, tx) = (self.env.clone(), monitor.clone(), reg_tx.clone());
            let all = all.clone();
            let name = format!("script:{}", slot.info.name);
            match self.spawn_thread(name, move || script_thread(env, slot, all, c, m, tx)) {
                Ok(h) => {
                    threads.push(h);
                    spawned += 1;
                }
                Err(e) => {
                    spawn_err = Some(format!("spawning a script thread: {e}"));
                    break;
                }
            }
        }
        if spawn_err.is_none() {
            let (env2, m2, s2, tx2) = (self.env.clone(), monitor.clone(), slots.clone(), reg_tx);
            match self.spawn_thread("script-monitor".into(), move || {
                monitor_thread(env2, s2, m2, tx2)
            }) {
                Ok(h) => mh = Some(h),
                Err(e) => spawn_err = Some(format!("spawning the monitor thread: {e}")),
            }
        }
        if let Some(message) = spawn_err {
            // Undo the start: no orphan threads, no ownership left claimed.
            for s in &slots {
                s.ctx.request_stop();
                store.release_all(&s.ctx.owner);
            }
            monitor.stop.store(true, Ordering::SeqCst);
            monitor.sig.raise();
            for t in threads.into_iter().chain(mh) {
                let _ = t.join();
            }
            return Err(ControlError::Internal { message });
        }
        let mh = mh.expect("monitor thread spawned");
        for _ in 0..=spawned {
            let _ = reg_rx.recv();
        }
        if self.env.hardware.is_some() {
            // Detached: it ends after its current long poll once stopped.
            let (stop, sig) = (Arc::new(AtomicBool::new(false)), Signal::new());
            let (env, all, st, sg) = (self.env.clone(), all.clone(), stop.clone(), sig.clone());
            match std::thread::Builder::new()
                .name("script-completions".into())
                .spawn(move || completion_thread(env, all, st, sg))
            {
                Ok(_) => g.poller = Some((stop, sig)),
                Err(e) => tracing::error!("spawning the completion thread: {e}"),
            }
        }
        g.slots = slots;
        g.threads = threads;
        g.monitor = Some((monitor, mh));
        g.running = true;
        Ok(())
    }

    /// Stops the run: the stop flag ends a blocking call at once and makes every
    /// runtime call fail, so handlers unwind (their uncommitted `state` is
    /// discarded); releases ownership (outputs go safe) at once, then waits
    /// for the threads. Committed state and timers stay available for
    /// [`snapshot`](Self::snapshot). Idempotent.
    ///
    /// A handler inside a HAL call is waited for until the call returns. (On
    /// a `VirtualClock`, a script inside `measure_od` needs time to advance:
    /// stop with auto-advance on.)
    pub fn stop(&self) {
        let _op = lock(&self.op);
        let (threads, monitor, slots) = {
            let mut g = lock(&self.inner);
            if !g.running {
                return;
            }
            g.running = false;
            if let Some((stop, sig)) = g.poller.take() {
                stop.store(true, Ordering::SeqCst);
                sig.raise();
            }
            // Each script's ownership is released as soon as it is told to
            // stop, not after the joins: a slow script must not keep another
            // script's heater at its last value (CONCURRENCY-REVIEW.md C7).
            // Late writes of a handler still unwinding are rejected by the
            // store's owner check.
            for s in &g.slots {
                s.ctx.request_stop();
                self.env.store.release_all(&s.ctx.owner);
            }
            (
                std::mem::take(&mut g.threads),
                g.monitor.take(),
                g.slots.clone(),
            )
        };
        for t in threads {
            let _ = t.join();
        }
        if let Some((m, h)) = monitor {
            m.stop.store(true, Ordering::SeqCst);
            m.sig.raise();
            let _ = h.join();
        }
        for s in &slots {
            let mut st = lock(&s.status);
            if st.failed.is_none() {
                st.state = ScriptState::Loaded;
            }
        }
    }

    /// Stops (if running) and removes the scripts' variables from the store.
    pub fn unload(&self) {
        self.stop();
        let mut g = lock(&self.inner);
        for ns in g.declared.keys() {
            let _ = self.env.store.remove_namespace(ns);
        }
        g.declared.clear();
        g.loaded.clear();
        g.slots.clear();
    }

    /// Pauses the run (device faulted / absent, HAL down): no new handler
    /// runs start; a run in progress finishes (its failures do not count
    /// towards `Failed`). State and timers are kept.
    ///
    /// Handler deadlines are suspended while paused: a handler blocked on the
    /// HAL during the outage is not failed for overrunning; on `resume` its
    /// deadline moves out by the length of the pause.
    pub fn pause(&self) {
        let mut at = lock(&self.paused_at);
        if at.is_none() {
            *at = Some(self.env.clock.now());
        }
        self.env.paused.store(true, Ordering::SeqCst);
    }

    /// Ends a pause: due handlers run once (`ev.missed` counts the rest).
    pub fn resume(&self) {
        let paused_for = lock(&self.paused_at)
            .take()
            .map(|t| self.env.clock.now().saturating_duration_since(t));
        let g = lock(&self.inner);
        // Before `paused` is cleared, so the monitor cannot see a deadline
        // that passed during the pause.
        if let Some(d) = paused_for {
            for s in &g.slots {
                if let Some(dl) = lock(&s.ctx.run).deadline.as_mut() {
                    *dl = *dl + d;
                }
            }
        }
        self.env.paused.store(false, Ordering::SeqCst);
        for s in &g.slots {
            s.ctx.wake.raise();
        }
        if let Some((m, _)) = &g.monitor {
            m.sig.raise();
        }
    }

    /// Whether the run is paused.
    pub fn is_paused(&self) -> bool {
        self.env.paused.load(Ordering::SeqCst)
    }

    /// Experiment time now (valid while running; frozen semantics are up to
    /// the coordinator otherwise).
    pub fn t_exp(&self) -> f64 {
        self.env.timeline.exp_now()
    }

    /// Shifts experiment time by `g` seconds (clock confirmation, §5.5):
    /// timers and run history move with it, so scheduling is unaffected.
    pub fn shift_exp_time(&self, g: f64) {
        let gi = lock(&self.inner);
        // Atomic against timer evaluation: every `timers` lock is held while
        // the timeline and the timers move (`timers` before `Timeline.base`),
        // so a script thread sees either all unshifted or all shifted
        // (CONCURRENCY-REVIEW.md C5).
        let mut timers: Vec<_> = gi.slots.iter().map(|s| lock(&s.timers)).collect();
        self.env.timeline.shift(g);
        for t in &mut timers {
            t.shift(g);
        }
        drop(timers);
        for s in &gi.slots {
            s.ctx.wake.raise();
        }
    }

    /// Status of every script (loaded scripts before the first start).
    pub fn status(&self) -> Vec<ScriptStatus> {
        let g = lock(&self.inner);
        if g.slots.is_empty() {
            return g
                .loaded
                .iter()
                .map(|(i, _)| ScriptStatus {
                    name: i.name.clone(),
                    state: ScriptState::Loaded,
                    sha256: i.sha256.clone(),
                    owns: i.decl.owns.clone(),
                    exports: exports_of(&i.decl, false),
                    options: exports_of(&i.decl, true),
                    timers: Vec::new(),
                    last_run: None,
                    consecutive_failures: 0,
                    last_error: None,
                })
                .collect();
        }
        g.slots
            .iter()
            .map(|s| {
                let st = lock(&s.status);
                ScriptStatus {
                    name: s.info.name.clone(),
                    state: st.state.clone(),
                    sha256: s.info.sha256.clone(),
                    owns: s.info.decl.owns.clone(),
                    exports: exports_of(&s.info.decl, false),
                    options: exports_of(&s.info.decl, true),
                    timers: lock(&s.timers).status(),
                    last_run: st.last_run.clone(),
                    consecutive_failures: st.consecutive,
                    last_error: st.last_error.clone(),
                }
            })
            .collect()
    }

    /// The committed `state` of `script` (read-only, for the API).
    pub fn script_state(
        &self,
        script: &str,
    ) -> ControlResult<serde_json::Map<String, serde_json::Value>> {
        let g = lock(&self.inner);
        g.slots
            .iter()
            .find(|s| s.info.name == script)
            .map(|s| lock(&s.ctx.state).committed_json())
            .ok_or_else(|| ControlError::NotFound {
                what: format!("script '{script}' (not started)"),
            })
    }

    /// A consistent-enough snapshot for a checkpoint: committed states (never
    /// a working copy), timers, failures and the store's persisted values.
    /// Empty before the first start.
    pub fn snapshot(&self) -> RestoreData {
        let g = lock(&self.inner);
        let mut r = RestoreData {
            values: self.env.store.persisted_values(),
            ..Default::default()
        };
        for s in &g.slots {
            let n = s.info.name.clone();
            {
                // Atomic with a handler's commit and its `after` timers.
                let t = lock(&s.timers);
                r.states
                    .insert(n.clone(), lock(&s.ctx.state).committed_json());
                r.timers.insert(n.clone(), t.persist());
            }
            if let Some(e) = &lock(&s.status).failed {
                r.failed.insert(n, e.clone());
            }
        }
        r
    }
}

impl Drop for ScriptHost {
    fn drop(&mut self) {
        self.stop();
    }
}

fn exports_of(d: &Declarations, options: bool) -> Vec<VarName> {
    d.vars
        .iter()
        .filter(|m| (m.kind == chibio_api::vars::VarKind::Option) == options)
        .map(|m| m.name.clone())
        .collect()
}

fn build_timers(
    c: &Compiled,
    saved: Option<&Vec<TimerState>>,
    now: f64,
    unconfirmed: bool,
) -> Timers {
    let mut t = Timers::default();
    match saved {
        None => {
            for (ev, h) in &c.decl.events {
                match ev {
                    EventSpec::Every(p) => t.add(h, Some(*p), now),
                    EventSpec::After(d) => t.add(h, None, now + d),
                    EventSpec::Event(_) => {}
                }
            }
        }
        Some(saved) => {
            let every: Vec<(&String, f64)> = c
                .decl
                .events
                .iter()
                .filter_map(|(e, h)| match e {
                    EventSpec::Every(p) => Some((h, *p)),
                    _ => None,
                })
                .collect();
            for (h, p) in &every {
                match saved
                    .iter()
                    .find(|s| &&s.handler == h && s.period_s.is_some())
                {
                    Some(s) => t.add(h, Some(*p), s.next_due_exp_s),
                    None => t.add(h, Some(*p), now),
                }
            }
            for s in saved {
                if s.period_s.is_none() && c.ctx.has_fn(&s.handler, 1) {
                    match &s.event {
                        // A queued event, still subscribed with this handler.
                        Some(e) => {
                            if c.decl.events.iter().any(|(spec, h)| {
                                h == &s.handler && matches!(spec, EventSpec::Event(n) if n == e)
                            }) {
                                t.add_event(&s.handler, e, s.next_due_exp_s);
                            }
                        }
                        None => t.add(&s.handler, None, s.next_due_exp_s),
                    }
                }
            }
            for s in saved {
                if let Some(l) = s.last_run_exp_s {
                    let e = t.last_run.entry(s.handler.clone()).or_insert(l);
                    *e = e.max(l);
                }
            }
        }
    }
    if unconfirmed {
        t.unreliable = t
            .timers
            .iter()
            .filter(|x| x.event.is_none())
            .map(|x| x.handler.clone())
            .collect();
    }
    t
}

// ---------------------------------------------------------------------------
// Threads
// ---------------------------------------------------------------------------

fn fail(env: &Env, slot: &Slot, error: String) {
    {
        let mut st = lock(&slot.status);
        if st.failed.is_some() {
            return;
        }
        st.failed = Some(error.clone());
        st.state = ScriptState::Failed {
            error: error.clone(),
        };
    }
    let name = &slot.info.name;
    tracing::error!(script = %name, "script failed: {error}");
    env.health.set_healthy(&slot.ctx.owner, false);
    let released = env.store.release_all(&slot.ctx.owner);
    env.recorder.event(
        "runtime",
        events::SCRIPT_FAILED,
        serde_json::json!({"script": name, "error": error, "released": released}),
    );
    slot.ctx.request_stop();
}

enum Next {
    Run(Fire),
    /// Wait until this monotonic time (`None`: for an event).
    Wait(Option<chibio_clock::MonoTime>),
}

fn script_thread(
    env: Arc<Env>,
    slot: Arc<Slot>,
    all: Arc<Vec<Arc<Slot>>>,
    mut c: Compiled,
    monitor: Arc<Monitor>,
    registered: std::sync::mpsc::Sender<()>,
) {
    let _p = env.clock.participant(&format!("script:{}", slot.info.name));
    let _end = EndGuard(&slot, &monitor);
    let _ = registered.send(());
    loop {
        slot.set_phase(Phase::Busy(env.clock.now()), &monitor);
        slot.ctx.wake.clear();
        if slot.ctx.stopped() || slot.failed() {
            break;
        }
        let next = {
            let mut t = lock(&slot.timers);
            let now = env.timeline.exp_now();
            match t.earliest() {
                _ if env.paused.load(Ordering::SeqCst) => Next::Wait(None),
                Some((i, due)) if due <= now + EPS => Next::Run(t.fire(i, now.max(due))),
                // Converted here, under the `timers` lock: a time shift
                // (which holds it) cannot fall between the due time and the
                // timeline it is converted with (that gave a deadline in the
                // past, which the monitor read as a stalled thread).
                Some((_, due)) => Next::Wait(Some(env.timeline.mono_of(due))),
                None => Next::Wait(None),
            }
        };
        match next {
            Next::Run(f) => run_handler(&env, &slot, &all, &mut c, f, &monitor),
            Next::Wait(at) => {
                slot.set_phase(Phase::Waiting(at), &monitor);
                env.clock.wait_until(at, Some(&slot.ctx.wake));
            }
        }
    }
}

fn ev_map(f: &Fire) -> Map {
    let mut m = Map::new();
    m.insert("handler".into(), Dynamic::from(f.handler.clone()));
    m.insert("now".into(), Dynamic::from_float(f.now));
    if let Some(e) = &f.event {
        // A named event (docs/EVENTS.md §3): no timer fields.
        let source = e.split_once('.').map_or("", |(s, _)| s);
        m.insert("event".into(), Dynamic::from(e.clone()));
        m.insert("source".into(), Dynamic::from(source.to_string()));
        m.insert("time".into(), Dynamic::from_float(f.scheduled));
        return m;
    }
    m.insert("scheduled".into(), Dynamic::from_float(f.scheduled));
    m.insert("dt".into(), Dynamic::from_float(f.dt));
    m.insert("missed".into(), Dynamic::from_int(f.missed));
    m.insert("first".into(), Dynamic::from_bool(f.first));
    m.insert("dt_reliable".into(), Dynamic::from_bool(f.dt_reliable));
    m
}

/// Queues event `name` (full name) at experiment time `time` for each of
/// `target`'s handlers subscribed to it; whether there was one.
fn deliver_into(t: &mut Timers, target: &Slot, name: &str, time: f64) -> bool {
    let mut any = false;
    for (spec, h) in &target.ctx.decl_events() {
        if matches!(spec, EventSpec::Event(n) if n == name) {
            if t.queued_events() >= MAX_QUEUED_EVENTS {
                if let Some(old) = t.drop_oldest_event() {
                    tracing::warn!(script = %target.info.name, "event queue full: dropped {old}");
                    target.ctx.log_warn_now(&format!(
                        "event queue full ({MAX_QUEUED_EVENTS}): dropped the oldest event {old}"
                    ));
                }
            }
            t.add_event(h, name, time);
            any = true;
        }
    }
    any
}

/// Publishes event `name` outside a script's commit (completion events):
/// each subscriber's queue is updated on its own.
fn publish(all: &[Arc<Slot>], name: &str, time: f64) {
    for target in all {
        if target.failed() || target.ctx.stopped() {
            continue;
        }
        let any = deliver_into(&mut lock(&target.timers), target, name, time);
        if any {
            target.ctx.wake.raise();
        }
    }
}

/// Issues a committed run's `pump_run` / `pulse` calls (docs/SCRIPTING.md
/// §5.1). A call the HAL rejects is logged as the script's error and ends at
/// once (its `done` event is emitted), so the script's chain continues.
fn start_actions(env: &Env, slot: &Slot, all: &[Arc<Slot>], actions: Vec<super::engine::ActionReq>) {
    let Some(hw) = &env.hardware else { return };
    let script = &slot.info.name;
    for a in actions {
        let tag = lock(&hw.actions).register(super::PendingAction {
            script: script.clone(),
            ns: a.ns.clone(),
            done: a.done.clone(),
            requested: a.duration.as_secs_f64(),
        });
        if let Err(e) = hw.adapters.start_action(&slot.ctx.owner, &a.action, a.duration, tag) {
            lock(&hw.actions).pending.remove(&tag);
            let what = if matches!(a.action, chibio_api::hal::TimedAction::Pump { .. }) { "pump_run" } else { "pulse" };
            slot.ctx.log_error_now(&format!("{what} on {}: {e}", a.ns));
            if let Some(d) = &a.done {
                publish(all, &format!("{script}.{d}"), env.timeline.exp_now());
            }
        }
    }
}

/// The end of a timed action: a warning in the script's log if it ended
/// early (not `completed`, nor `replaced` by the script itself), then its
/// `done` event.
fn finish_action(all: &[Arc<Slot>], p: &super::PendingAction, reason: &str, ran: f64, time: f64) {
    if reason != "completed" && reason != "replaced" {
        if let Some(slot) = all.iter().find(|s| s.info.name == p.script) {
            slot.ctx.log_warn_now(&format!(
                "{} ended early ({reason}) after {ran:.1} s of {:.1} s",
                p.ns, p.requested
            ));
        }
    }
    if let Some(d) = &p.done {
        publish(all, &format!("{}.{d}", p.script), time);
    }
}

/// How long one `wait_events` long poll may block.
const POLL_WAIT: Duration = Duration::from_secs(2);

/// Delivers the HAL's completions of this process's timed actions
/// (docs/EVENTS.md §5): long-polls `wait_events` until stopped.
fn completion_thread(env: Arc<Env>, all: Arc<Vec<Arc<Slot>>>, stop: Arc<AtomicBool>, sig: Signal) {
    let Some(hw) = env.hardware.clone() else { return };
    while !stop.load(Ordering::SeqCst) {
        let after = lock(&hw.actions).last_seq;
        let r = match hw.reactor.wait_events(after, POLL_WAIT) {
            Ok(r) => r,
            Err(e) => {
                tracing::debug!("wait_events: {e}");
                let at = env.clock.now() + Duration::from_secs(1);
                env.clock.wait_until(Some(at), Some(&sig));
                continue;
            }
        };
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let now = env.timeline.exp_now();
        let mut ended = Vec::new();
        {
            let mut a = lock(&hw.actions);
            if a.instance.is_some_and(|i| i != r.instance_id) {
                // The HAL restarted: it switched everything off; what was in
                // flight has ended. Its new buffer starts over.
                for (_, p) in a.pending.drain() {
                    ended.push((p, "hal_restart".to_string(), 0.0, now));
                }
                a.last_seq = 0;
                a.instance = Some(r.instance_id);
            } else {
                a.instance = Some(r.instance_id);
                if r.truncated {
                    tracing::warn!("completion events were lost (HAL buffer overflow)");
                }
                for e in r.events {
                    a.last_seq = a.last_seq.max(e.seq);
                    if let Some(p) = a.pending.remove(&e.tag) {
                        let reason = serde_json::to_value(e.reason)
                            .ok()
                            .and_then(|v| v.as_str().map(str::to_string))
                            .unwrap_or_default();
                        ended.push((p, reason, e.ran.as_secs_f64(), now - e.age.as_secs_f64()));
                    }
                }
            }
            drop(a);
            for (p, reason, ran, time) in ended {
                finish_action(&all, &p, &reason, ran, time);
            }
        }
    }
}

fn run_handler(
    env: &Env,
    slot: &Slot,
    all: &[Arc<Slot>],
    c: &mut Compiled,
    f: Fire,
    monitor: &Monitor,
) {
    let ctx = &slot.ctx;
    let len = match f.period {
        Some(p) => Duration::from_secs_f64(p),
        None => env.limits.after_deadline,
    };
    let start = env.clock.now();
    let started = env.clock.wall();
    lock(&slot.status).state = ScriptState::InHandler {
        handler: f.handler.clone(),
        since: started,
    };
    lock(&ctx.state).begin();
    ctx.begin_run(&f.handler, Some((start + len, len)));
    monitor.sig.raise();

    let paused_before = env.paused.load(Ordering::SeqCst);
    slot.set_phase(Phase::Handler, monitor);
    let res = c.call(&f.handler, ev_map(&f));
    slot.set_phase(Phase::Busy(env.clock.now()), monitor);
    let effects = ctx.end_run();
    // A run's effects apply together, and only if it succeeds: the state
    // (checked first), the device-variable writes (all or nothing, one store
    // step), the `after` timers and the records.
    // The state commit and the `after` timers are one critical section
    // against `snapshot` and `shift_exp_time` (both take `timers` first). An
    // `after` due time is computed here, in the timeline of the moment, from
    // how long ago it was requested.
    let res = res.and_then(|()| {
        lock(&ctx.state)
            .check_size(env.limits.max_state_bytes)
            .map_err(ScriptError::plain)?;
        if !ctx.stopped() {
            env.store
                .write_many(effects.writes, crate::store::Writer::Script(&ctx.name))
                .map_err(|e| ScriptError::plain(format!("applying the run's writes: {e}")))?;
        }
        // With events to publish, every script's timers are locked (in slot
        // order, as `shift_exp_time` does), so the publication is atomic
        // with this commit for `snapshot`.
        let me = all.iter().position(|s| std::ptr::eq(&**s, slot));
        let publish = !effects.emits.is_empty() && me.is_some();
        // The failed flags are read BEFORE any `timers` lock is taken: `failed()`
        // locks `status`, and `status` is ordered before `timers` (`status()`
        // takes them in that order; the reverse is an AB-BA deadlock).
        let failed: Vec<bool> =
            if publish { all.iter().map(|s| s.failed()).collect() } else { Vec::new() };
        let mut ts: Vec<MutexGuard<'_, Timers>> = if publish {
            all.iter().map(|s| lock(&s.timers)).collect()
        } else {
            vec![lock(&slot.timers)]
        };
        let own = if publish { me.unwrap_or(0) } else { 0 };
        lock(&ctx.state)
            .commit(env.limits.max_state_bytes)
            .map_err(ScriptError::plain)?;
        let (exp, mono) = (env.timeline.exp_now(), env.clock.now());
        for (h, d, at) in effects.afters {
            ts[own].add(&h, None, exp - (mono - at).as_secs_f64() + d);
        }
        let mut woken = Vec::new();
        if publish {
            for (name, d, at) in &effects.emits {
                let time = exp - (mono - *at).as_secs_f64() + d;
                for (k, target) in all.iter().enumerate() {
                    if failed[k] {
                        continue;
                    }
                    if deliver_into(&mut ts[k], target, name, time) {
                        woken.push(k);
                    }
                }
            }
        }
        drop(ts);
        for k in woken {
            all[k].ctx.wake.raise();
        }
        for row in effects.records {
            env.recorder.sample(&ctx.name, row);
        }
        Ok(())
    });
    let ok = res.is_ok();
    if ok && !effects.actions.is_empty() {
        start_actions(env, slot, all, effects.actions);
    }
    let duration_s = (env.clock.now() - start).as_secs_f64();
    match res {
        Ok(()) => {
            // Lock order: `status` before `timers` (see `status()`); never
            // take `status` while holding `timers`.
            lock(&slot.status).consecutive = 0;
        }
        Err(e) => {
            lock(&ctx.state).rollback();
            let deadline = ctx.deadline_hit.load(Ordering::SeqCst);
            if slot.failed() {
                // Failed by the monitor meanwhile.
            } else if deadline {
                fail(env, slot, e.message.clone());
            } else if ctx.stopped() {
                // A stop interrupted the run: not a failure.
            } else {
                let paused = paused_before || env.paused.load(Ordering::SeqCst);
                let consecutive = {
                    let mut st = lock(&slot.status);
                    if !paused {
                        st.consecutive += 1;
                    }
                    st.last_error = Some(ScriptErrorInfo {
                        message: e.message.clone(),
                        handler: Some(f.handler.clone()),
                        line: e.line,
                        column: e.column,
                        at: env.clock.wall(),
                    });
                    st.consecutive
                };
                tracing::warn!(script = %slot.info.name, handler = %f.handler, "handler failed: {e}");
                env.recorder.event(
                    &slot.info.name,
                    events::SCRIPT_ERROR,
                    serde_json::json!({
                        "script": slot.info.name, "handler": f.handler,
                        "error": e.to_string(), "consecutive": consecutive,
                    }),
                );
                if consecutive >= env.limits.max_failures {
                    fail(
                        env,
                        slot,
                        format!("{consecutive} consecutive failed runs; last: {e}"),
                    );
                }
            }
        }
    }
    let run = HandlerRun {
        handler: f.handler.clone(),
        started,
        duration_s,
        ok,
    };
    {
        let mut st = lock(&slot.status);
        st.last_run = Some(run.clone());
        if st.failed.is_none() {
            st.state = ScriptState::Idle;
        }
    }
    env.recorder.run_finished(&slot.info.name, &run);
}

fn monitor_thread(
    env: Arc<Env>,
    slots: Vec<Arc<Slot>>,
    m: Arc<Monitor>,
    registered: std::sync::mpsc::Sender<()>,
) {
    let _p = env.clock.participant("script-monitor");
    let _ = registered.send(());
    loop {
        m.sig.clear();
        if m.stop.load(Ordering::SeqCst) {
            break;
        }
        let now = env.clock.now();
        let mut earliest = None;
        let mut overdue = Vec::new();
        for s in &slots {
            if s.failed() {
                continue;
            }
            let r = lock(&s.ctx.run);
            // A paused run's deadlines are suspended (see `pause`).
            if let Some(d) = r.deadline.filter(|_| !env.paused.load(Ordering::SeqCst)) {
                if now >= d {
                    overdue.push((
                        s.clone(),
                        format!(
                            "handler '{}' exceeded its deadline of {} s",
                            r.handler,
                            r.deadline_len.as_secs_f64()
                        ),
                    ));
                } else if earliest.is_none_or(|e| d < e) {
                    earliest = Some(d);
                }
            }
        }
        for (s, msg) in overdue {
            s.ctx.deadline_hit.store(true, Ordering::SeqCst);
            fail(&env, &s, msg);
        }
        // Liveness of the script threads themselves.
        let mut stalled = Vec::new();
        for s in &slots {
            let phase = *lock(&s.phase);
            if s.failed() || s.ctx.stopped() {
                continue;
            }
            let limit = match phase {
                Phase::Ended => {
                    stalled.push((s.clone(), "the script thread ended unexpectedly".to_string()));
                    continue;
                }
                Phase::Busy(since) => since + STALL,
                Phase::Waiting(Some(due)) => due + STALL,
                Phase::Waiting(None) | Phase::Handler => continue,
            };
            if now >= limit {
                stalled.push((
                    s.clone(),
                    format!("the script thread made no progress for {} s ({phase:?})", STALL.as_secs()),
                ));
            } else if earliest.is_none_or(|e| limit < e) {
                earliest = Some(limit);
            }
        }
        for (s, msg) in stalled {
            fail(&env, &s, msg);
        }
        env.clock.wait_until(earliest, Some(&m.sig));
    }
}
