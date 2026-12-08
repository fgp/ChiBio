//! The Rhai script runtime (WP 3.1; docs/SCRIPTING.md is the user-facing
//! API; REFACTORING.md §5.4.3–§5.4.6, §5.5).
//!
//! # Pieces
//! * [`ScriptHost`] — the API the coordinator (WP 3.2) uses: load scripts
//!   from source strings (validating them and the ownership conflicts),
//!   start / stop / pause / restore them, status and committed `state` per
//!   script, and a [`RestoreData`] snapshot for checkpoints.
//! * One **thread per script** runs its handlers in due order; handlers of
//!   one script never overlap. A **monitor thread** fails scripts whose
//!   handler run exceeds its deadline even when the thread is wedged in
//!   native code.
//! * Each script has its own Rhai engine (`engine.rs`): limits, the load
//!   phase, device variables through a resolver + shared handles, `state`.
//!
//! # Time
//! Every wait goes through the [`Clock`] (script threads and the monitor are
//! `VirtualClock` participants). Timers run on **experiment time** `t_exp`
//! (seconds): the coordinator passes `t_exp` at start, and the host derives
//! it from the monotonic clock afterwards ([`ScriptHost::t_exp`]); a clock
//! confirmation shifts it ([`ScriptHost::shift_exp_time`]).
//!
//! The "compute between blocking runtime calls" limit uses **real** time
//! (`std::time::Instant`): it guards the CPU, and virtual time does not move
//! while a script computes.
//!
//! # Liveness (§5.4.6)
//! A script's owner entry in the adapters' [`HealthRegistry`] is healthy
//! while it runs normally. A run over its deadline, or `max_failures`
//! consecutive failed runs, make the script `Failed`: unhealthy, ownership
//! released (outputs go safe), `script_failed` event, thread ends. Other
//! scripts are unaffected. Panics in native functions are caught and become
//! script errors.

mod convert;
mod engine;
mod host;
mod recorder;
mod state;
mod timers;

#[cfg(test)]
mod tests;

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chibio_api::hal::Reactor;
use chibio_clock::{Clock, MonoTime};

use crate::adapters::measure::Measure;
use crate::adapters::{HealthRegistry, RawAdapters};
use crate::store::Store;

pub use engine::{Declarations, EventSpec};
pub use host::{RestoreData, ScriptHost, ScriptInfo, StartOptions};
pub use recorder::{MemoryRecorder, NullRecorder, Recorded, Recorder};

/// Limits and deadlines (docs/SCRIPTING.md §7).
#[derive(Clone, Debug, PartialEq)]
pub struct Limits {
    /// Rhai operations between two blocking runtime calls.
    pub max_operations: u64,
    /// Real compute time between two blocking runtime calls.
    pub max_compute: Duration,
    pub max_call_depth: usize,
    /// Characters per string.
    pub max_string_len: usize,
    /// Elements per array / map.
    pub max_collection_len: usize,
    /// Serialised size of a script's `state`.
    pub max_state_bytes: usize,
    /// Deadline of an `after` handler run (an `every` run's is its period).
    pub after_deadline: Duration,
    /// Consecutive failed runs before the script is `Failed`.
    pub max_failures: u32,
    /// Longest `sleep(s)`.
    pub max_sleep_s: f64,
    /// Shortest `every(p)`.
    pub min_period_s: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_operations: 1_000_000,
            max_compute: Duration::from_secs(1),
            max_call_depth: 32,
            max_string_len: 64 * 1024,
            max_collection_len: 10_000,
            max_state_bytes: 256 * 1024,
            after_deadline: Duration::from_secs(600),
            max_failures: 3,
            max_sleep_s: 3600.0,
            min_period_s: 1.0,
        }
    }
}

/// What the measurement functions and `read_temperatures()` run against.
pub struct Hardware {
    pub measure: Measure,
    pub adapters: Arc<RawAdapters>,
}

impl Hardware {
    /// Measurement functions on `reactor`, reporting `boot_epoch`s to the
    /// adapters (so a power loss seen by a measurement triggers a re-apply).
    pub fn new(
        reactor: Arc<dyn Reactor>,
        store: Arc<Store>,
        clock: Arc<dyn Clock>,
        adapters: Arc<RawAdapters>,
    ) -> Arc<Hardware> {
        let a = adapters.clone();
        let measure = Measure::new(reactor, store, clock)
            .with_epoch_observer(Arc::new(move |e| a.observe_boot_epoch(e)));
        Arc::new(Hardware { measure, adapters })
    }
}

/// Everything the runtime needs from its surroundings.
pub struct RuntimeEnv {
    pub store: Arc<Store>,
    pub clock: Arc<dyn Clock>,
    /// The adapters' liveness registry (script owners are marked here).
    pub health: Arc<HealthRegistry>,
    /// `None`: measurement functions fail with a script error.
    pub hardware: Option<Arc<Hardware>>,
    pub recorder: Arc<dyn Recorder>,
    /// Backs `clock_confirmed()` (the supervisor's trust state, §5.5).
    pub clock_confirmed: Arc<dyn Fn() -> bool + Send + Sync>,
    pub limits: Limits,
}

impl RuntimeEnv {
    /// An environment without hardware, recording nothing, clock confirmed,
    /// default limits.
    pub fn new(store: Arc<Store>, clock: Arc<dyn Clock>, health: Arc<HealthRegistry>) -> Self {
        RuntimeEnv {
            store,
            clock,
            health,
            hardware: None,
            recorder: Arc::new(NullRecorder),
            clock_confirmed: Arc::new(|| true),
            limits: Limits::default(),
        }
    }

    pub fn with_hardware(mut self, hw: Arc<Hardware>) -> Self {
        self.hardware = Some(hw);
        self
    }

    pub fn with_recorder(mut self, r: Arc<dyn Recorder>) -> Self {
        self.recorder = r;
        self
    }

    pub fn with_clock_confirmed(mut self, f: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.clock_confirmed = f;
        self
    }

    pub fn with_limits(mut self, l: Limits) -> Self {
        self.limits = l;
        self
    }
}

/// Experiment time ↔ monotonic time.
pub(crate) struct Timeline {
    clock: Arc<dyn Clock>,
    /// `(mono, t_exp)` at the same instant.
    base: Mutex<(MonoTime, f64)>,
}

impl Timeline {
    fn base(&self) -> (MonoTime, f64) {
        *self.base.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set(&self, t_exp: f64) {
        *self.base.lock().unwrap_or_else(|e| e.into_inner()) = (self.clock.now(), t_exp);
    }

    pub fn shift(&self, g: f64) {
        self.base.lock().unwrap_or_else(|e| e.into_inner()).1 += g;
    }

    pub fn exp_now(&self) -> f64 {
        let (m, e) = self.base();
        e + (self.clock.now() - m).as_secs_f64()
    }

    pub fn mono_of(&self, t: f64) -> MonoTime {
        let (m, e) = self.base();
        // Round up so that `exp_now()` at the returned time is ≥ t.
        m + Duration::from_secs_f64((t - e).max(0.0)) + Duration::from_nanos(1)
    }
}

/// The shared environment (internal).
pub(crate) struct Env {
    pub store: Arc<Store>,
    pub clock: Arc<dyn Clock>,
    pub health: Arc<HealthRegistry>,
    pub hardware: Option<Arc<Hardware>>,
    pub recorder: Arc<dyn Recorder>,
    pub clock_confirmed: Arc<dyn Fn() -> bool + Send + Sync>,
    pub limits: Limits,
    pub timeline: Timeline,
    pub paused: AtomicBool,
}

impl Env {
    fn new(e: RuntimeEnv) -> Arc<Env> {
        Arc::new(Env {
            timeline: Timeline {
                clock: e.clock.clone(),
                base: Mutex::new((e.clock.now(), 0.0)),
            },
            store: e.store,
            clock: e.clock,
            health: e.health,
            hardware: e.hardware,
            recorder: e.recorder,
            clock_confirmed: e.clock_confirmed,
            limits: e.limits,
            paused: AtomicBool::new(false),
        })
    }
}
