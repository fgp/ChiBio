//! The reactor coordinator (WP 3.2b): one reactor's run inside the current
//! experiment — lifecycle, script snapshots, recording, checkpoints, resume,
//! clock corrections — and the in-process [`ReactorControl`] implementation
//! (REFACTORING.md §5.4.7–§5.4.11, §5.5; docs/STATE.md).
//!
//! # Pieces
//! * [`Coordinator`] owns the device's [`Store`], [`RawAdapters`] (thread),
//!   [`ScriptHost`] and [`DataSink`], plus a **maintenance thread** that
//!   polls the HAL (`info`, every `poll_interval`), drives the device-state
//!   transitions (waiting → idle, running ⇄ paused, pending resume), asks the
//!   [`ClockTrustSource`] and applies clock confirmations, flushes records
//!   and writes rate-limited checkpoints.
//! * [`sink::DataSink`] — time context, record stream, history, alerts.
//!   Script threads write into it through [`sink::RunRecorder`] without ever
//!   waiting for disk I/O.
//! * `control.rs` — `impl ReactorControl for Coordinator`.
//!
//! # Locks and threads
//! * `life` (one mutex) serialises lifecycle work: `start`, `stop`,
//!   `join/leave_experiment`, resume, pause/resume, checkpoints. Lifecycle
//!   API calls may wait for it (e.g. behind a checkpoint's I/O); read-only API
//!   calls never take it.
//! * `status` (an `RwLock`) holds what `status()` reports and is updated at
//!   every transition; API reads take it briefly. It is a **leaf**: no other
//!   lock is taken while it is held (`status()` collects the adapter, script
//!   and sink values first).
//! * Lifecycle API calls (`start`, `stop`, `join`, `leave`, `configure`) take
//!   `life` through `life_by`: they refuse once the shutdown began and once
//!   their RPC deadline has passed while they waited (the client has already
//!   been told `Timeout`; see `Served`).
//! * The maintenance thread only ever `try_lock`s `life` (it retries 50 ms
//!   later), so it never blocks behind a `stop` that waits for script
//!   threads — on a `VirtualClock` it stays a well-behaved participant.
//! * No API call waits for a script thread; `stop` waits only for the script
//!   threads to observe the stop flag (§5.4.9).
//!
//! # Lifecycle (§5.4.7)
//! ```text
//! WaitingForReactor ─(device Ready)─► Idle ─start─► Running ─stop─► Stopping ─► Idle
//!        ▲                            │               │  ▲
//!        └──── device not Ready ◄─────┘   not Ready ─►│  │◄─ Ready again
//!                                                   Paused
//! ```
//! A process that joins an experiment whose checkpoint says `running` waits
//! in `WaitingForReactor {resume_pending}` and resumes as soon as the device
//! is Ready (never waiting for the clock).
//!
//! # Experiment time and segments (STATE.md §4, §6.3)
//! * The first start in an experiment opens segment 0 at `t_exp = 0`. It
//!   requires a trusted clock (`ClockUnconfirmed` otherwise): the zero-gap
//!   rule cannot express "t_wall wrong but t_exp right", and a user is
//!   present to confirm the time (same reasoning as `create_experiment`).
//! * Every later start or resume opens a new segment.
//!   * Within one process (stop → start), monotonic time continues: no gap.
//!   * From a checkpoint (process restart): if the clock is trusted, the
//!     previous segment was not tentative and `wall ≥ last_commit_wall`, the
//!     real gap is added; otherwise the gap is assumed 0 and the segment is
//!     tentative, anchored at the checkpoint's `last_commit_wall`
//!     (`ev.dt_reliable = false` for the first run of each handler). A
//!     previous tentative segment becomes `clock_unresolved`.
//!   * Without a checkpoint but with records (crash before the first
//!     checkpoint), the last record serves as the base.
//! * While tentative, `t_wall = last_commit_wall + (mono − mono_resume)`.
//!   When the clock becomes trusted, `G = (wall − (mono − mono_resume)) −
//!   last_commit_wall`; experiment time (and the runtime) shift by `G` and a
//!   `clock_confirmed` record is written for every segment opened since that
//!   resume.
//! * A device fault or a HAL outage pauses the run without a new segment
//!   (time is continuous in the process).
//!
//! # Recording (§5.4.11, STATE.md §6.2)
//! Every successfully completed handler run writes one `sample` (source: the
//! script) with every `record`-flagged variable and marks the checkpoint
//! dirty. Events: `start`, `stop`, `resume`, `checkpoint_fallback`,
//! `data_fallback`, script errors/failures (from the runtime),
//! `ownership_changed` (store hook), `device_unavailable`, `device_ready`,
//! `slot_changed`, `outputs_reapplied`, `heater_locked/unlocked`,
//! `variable_set`, `od_calibrated`. Every record carries the slot from the
//! latest HAL `info`. Flushes: every `flush_interval` (60 s), at every
//! lifecycle change and before every checkpoint.
//!
//! # Checkpoints (§5.4.8, STATE.md §5)
//! At most one per `checkpoint_interval` (60 s) while dirty; forced (with a
//! flush first) at start, stop, leave and shutdown. Order: flush records →
//! `last_flushed_seq` into `run.json` → write. On clean shutdown the
//! lifecycle stays `running` (the run resumes after the restart) and the
//! desired outputs are taken *before* the scripts stop, so they are
//! re-applied at the resume.
//!
//! # Supervisor integration (docs/RPC.md; open for WP 4.2)
//! * `chibio-reactor` joins the current experiment at start-up by reading
//!   `state/current_experiment.json` ([`Coordinator::join_current`]); the
//!   supervisor's `join_experiment` for the same folder is then a no-op, and
//!   `create_experiment` / `end_experiment` use `join_experiment` /
//!   `leave_experiment`.
//! * `status().joined` turns true at the first start (`reactor.json`
//!   written); the supervisor appends the device to `experiment.json →
//!   devices` (the CSV exporter needs that).
//! * Clock trust is asked from the supervisor (`time_status`) with
//!   systemd-timesyncd's flag file as the fallback ([`trust`]).
//!
//! # Crash semantics
//! Dropping a `Coordinator` without [`Coordinator::shutdown`] behaves like a
//! crash: threads stop, leases are released, nothing more is written
//! (records not yet flushed are lost). Tests use that to simulate crashes.

mod control;
mod served;
pub use served::Served;
pub mod history;
pub mod sink;
pub mod trust;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, TryLockError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chibio_api::RAW_RESOURCES;
use chibio_api::control::{
    CheckpointInfo, ControlError, ControlResult, ExperimentRef, RunConfig, RunState,
    ScriptSource as ApiScriptSource, ScriptSpec,
};
use chibio_api::data::{
    HistoryFile, PersistedLifecycle, PersistedScriptState, ReactorFile, Record, RunCheckpoint,
    SCHEMA_VERSION, ScriptStateFile, VarsFile, events,
};
use chibio_api::hal::{Controller, LedVersion, Reactor, ReactorInfo, ReactorState};
use chibio_api::ids::DeviceId;
use chibio_api::safety::SafetyConfig;
use chibio_api::time::ClockTrust;
use chibio_api::vars::{Owner, Value, VarKind, VarName};
use chibio_clock::{Clock, EpochMs, MonoTime, Signal};
use serde_json::json;

use crate::adapters::vars::{DeviceFacts, declare_standard};
use crate::adapters::{AdapterConfig, AdapterThread, HealthRegistry, RawAdapters};
use crate::runtime::{Hardware, Limits, RestoreData, RuntimeEnv, ScriptHost, StartOptions};
use crate::storage::{
    CheckpointLoader, CheckpointPayload, CheckpointWriter, ClockCorrections, ExperimentStore, Io,
    Layout, LoadOutcome, LoadedCheckpoint, RecordReader, RecordWriter, ScriptSource, StorageConfig,
    StorageError, WriteOutcome,
};
use crate::store::{Store, StoreEvent, Writer};
use sink::{Anchor, DataSink, RunRecorder, Stream};
use trust::ClockTrustSource;

/// How long a clean shutdown waits for the lifecycle lock.
const SHUTDOWN_LIFE_WAIT: Duration = Duration::from_secs(10);

/// How often the readable name is re-read from `experiment.json`.
const NAME_REFRESH: Duration = Duration::from_secs(30);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn io_error(e: impl std::fmt::Display) -> ControlError {
    ControlError::Io {
        message: e.to_string(),
    }
}

/// Settings of a coordinator.
#[derive(Clone, Debug)]
pub struct CoordinatorConfig {
    pub device_id: DeviceId,
    /// Data root (`/root/chibio`): `state/`, `experiments/`.
    pub data_dir: PathBuf,
    /// Script library root for `ScriptSource::Library` (default
    /// `<data_dir>/scripts`).
    pub script_dir: PathBuf,
    pub storage: StorageConfig,
    pub limits: Limits,
    /// HAL `info` poll and clock-trust poll interval (default 2 s, RPC.md §5).
    pub poll_interval: Duration,
}

impl CoordinatorConfig {
    pub fn new(device_id: DeviceId, data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        CoordinatorConfig {
            device_id,
            script_dir: data_dir.join("scripts"),
            data_dir,
            storage: StorageConfig::default(),
            limits: Limits::default(),
            poll_interval: Duration::from_secs(2),
        }
    }
}

/// Where the checkpoint-based time base of a run comes from.
#[derive(Clone, Debug, PartialEq)]
struct Base {
    elapsed_s: f64,
    last_commit_wall: EpochMs,
    segment: u32,
    tentative: bool,
}

/// A reactor run on disk (this device in the current experiment).
struct Run {
    /// `None` until the first start.
    reactor: Option<ReactorFile>,
    ckpt: CheckpointWriter,
    /// The checkpoint resumed from, until the run is started/resumed.
    loaded: Option<LoadedCheckpoint>,
    /// Time base for the next start/resume when no stream is live.
    base: Option<Base>,
    /// Highest segment found in the packets.
    max_segment: Option<u32>,
    /// `last_seq` found in the packets when the run was opened.
    data_seq: u64,
    /// Events to write as soon as the stream is live (fallbacks).
    pending: Vec<(String, serde_json::Value)>,
    fallback: bool,
    unresolved: Vec<u32>,
    last_ckpt_mono: Option<MonoTime>,
}

#[derive(Default)]
struct Life {
    experiment: Option<ExperimentRef>,
    config: Option<RunConfig>,
    run: Option<Run>,
    /// The script host has been started for this run in this process.
    host_started: bool,
    /// The run is active (Running or Paused): persisted as `running`.
    active: bool,
    resume_pending: bool,
    /// Why the run cannot start / resume (e.g. no valid checkpoint).
    error: Option<String>,
}

/// Consecutive failed HAL polls (every `poll_interval`, 2 s) before the run
/// is paused, unless the HAL refuses the connection.
const HAL_POLL_FAILURES: u32 = 3;

struct StatusCell {
    run_state: RunState,
    info: Option<ReactorInfo>,
    hal_ok: bool,
    /// Consecutive failed `info()` polls (see [`HAL_POLL_FAILURES`]).
    hal_poll_failures: u32,
    /// `HalHealth::started_at` of the HAL process last talked to: a different
    /// value after an outage means the HAL restarted (its `boot_epoch` starts
    /// at 1 again, so the epoch comparison alone can miss it).
    hal_started: Option<EpochMs>,
    /// A HAL restart was detected and the outputs have not been re-applied
    /// yet (kept until the device is Ready again: the restart is detected
    /// once, possibly while the device is still initialising).
    reapply_pending: bool,
    experiment: Option<ExperimentRef>,
    joined: bool,
    run_config: Option<RunConfig>,
    name: Option<String>,
    last_checkpoint: Option<CheckpointInfo>,
}

pub(crate) struct Inner {
    cfg: CoordinatorConfig,
    device: DeviceId,
    clock: Arc<dyn Clock>,
    hal: Arc<dyn Controller>,
    reactor: Arc<dyn Reactor>,
    trust_src: Arc<dyn ClockTrustSource>,
    /// Cached trust state (updated by the maintenance thread).
    trust: Mutex<ClockTrust>,
    trusted: Arc<AtomicBool>,
    store: Arc<Store>,
    adapters: Arc<RawAdapters>,
    hw: Arc<Hardware>,
    host: ScriptHost,
    sink: Arc<DataSink>,
    exps: ExperimentStore,
    life: Mutex<Life>,
    status: RwLock<StatusCell>,
    wake: Signal,
    stop: AtomicBool,
    /// Set first thing in [`Coordinator::shutdown`]: from then on no
    /// lifecycle operation (start, stop, join, leave, configure, resume) acts,
    /// so none can run after the final checkpoint (C13).
    shutting_down: AtomicBool,
    started: MonoTime,
    names_at: Mutex<Option<MonoTime>>,
}

/// One reactor's coordinator. See the module docs.
pub struct Coordinator {
    inner: Arc<Inner>,
    threads: Mutex<(Option<JoinHandle<()>>, Option<AdapterThread>)>,
}

impl Coordinator {
    /// Builds the store (safety from the HAL's health, test profile if the HAL
    /// is unreachable), adapters, runtime and sink, and starts the adapter and
    /// maintenance threads. Does not join an experiment.
    pub fn new(
        cfg: CoordinatorConfig,
        clock: Arc<dyn Clock>,
        hal: Arc<dyn Controller>,
        trust_src: Arc<dyn ClockTrustSource>,
    ) -> ControlResult<Arc<Coordinator>> {
        let device = cfg.device_id.clone();
        let reactor = hal.reactor(&device);
        let health0 = hal.health().ok();
        let hal_started = health0.as_ref().map(|h| h.started_at);
        let safety = health0.map(|h| h.safety).unwrap_or_else(SafetyConfig::test);
        let info = reactor.info().ok();
        let store = Store::new(clock.clone(), &safety);
        declare_standard(
            &store,
            &safety,
            &DeviceFacts {
                id: device.to_string(),
                slot: info
                    .as_ref()
                    .and_then(|i| i.slot)
                    .map(|s| s.to_string())
                    .unwrap_or_default(),
                led_version: match info.as_ref().and_then(|i| i.led_version) {
                    Some(LedVersion::V2) => 2,
                    _ => 1,
                },
                boot_epoch: info.as_ref().map(|i| i.boot_epoch as i64).unwrap_or(0),
            },
        )?;
        let health = HealthRegistry::new();
        let adapters = RawAdapters::new(
            store.clone(),
            reactor.clone(),
            clock.clone(),
            health.clone(),
            AdapterConfig::from_safety(&safety),
        );
        let hw = Hardware::new(
            reactor.clone(),
            store.clone(),
            clock.clone(),
            adapters.clone(),
        );
        let sink = DataSink::new(clock.clone(), store.clone(), cfg.storage.flush_interval());
        sink.set_slot(info.as_ref().and_then(|i| i.slot));
        let trusted = Arc::new(AtomicBool::new(trust_src.trust().is_trusted()));
        let t2 = trusted.clone();
        let env = RuntimeEnv::new(store.clone(), clock.clone(), health)
            .with_hardware(hw.clone())
            .with_recorder(Arc::new(RunRecorder { sink: sink.clone() }))
            .with_clock_confirmed(Arc::new(move || t2.load(Ordering::SeqCst)))
            .with_limits(cfg.limits.clone());
        let host = ScriptHost::new(env);
        subscribe_ownership(&store, &sink);
        let exps = ExperimentStore::new(Layout::new(&cfg.data_dir), Io::new(), clock.clone());
        // Not ok until `health()` succeeded too: the first poll retries it
        // and applies the real safety config (CONCURRENCY-REVIEW.md C6).
        let hal_ok = info.is_some() && hal_started.is_some();
        let trust0 = trust_src.trust();
        let inner = Arc::new(Inner {
            device,
            clock: clock.clone(),
            hal,
            reactor,
            trust_src,
            trust: Mutex::new(trust0),
            trusted,
            store,
            adapters: adapters.clone(),
            hw,
            host,
            sink,
            exps,
            life: Mutex::new(Life::default()),
            status: RwLock::new(StatusCell {
                run_state: RunState::WaitingForReactor {
                    resume_pending: false,
                },
                info,
                hal_ok,
                hal_poll_failures: 0,
                hal_started,
                reapply_pending: false,
                experiment: None,
                joined: false,
                run_config: None,
                name: None,
                last_checkpoint: None,
            }),
            wake: Signal::new(),
            stop: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            started: clock.now(),
            names_at: Mutex::new(None),
            cfg,
        });
        let adt = adapters.spawn();
        let i2 = inner.clone();
        let (reg_tx, reg_rx) = std::sync::mpsc::channel::<()>();
        let mh = std::thread::Builder::new()
            .name("coordinator".into())
            .spawn(move || maintenance(i2, reg_tx))
            .map_err(|e| ControlError::Internal {
                message: format!("spawning the coordinator thread: {e}"),
            })?;
        let _ = reg_rx.recv();
        Ok(Arc::new(Coordinator {
            inner,
            threads: Mutex::new((Some(mh), Some(adt))),
        }))
    }

    /// The variable store (tests, diagnostics).
    pub fn store(&self) -> &Arc<Store> {
        &self.inner.store
    }

    /// The script runtime (tests, diagnostics).
    pub fn host(&self) -> &ScriptHost {
        &self.inner.host
    }

    /// Wakes the maintenance thread (poll the HAL and the clock now).
    pub fn poke(&self) {
        self.inner.wake.raise();
    }

    /// Joins the current experiment as recorded on disk
    /// (`ExperimentStore::current_experiment`), if any. Used at process start.
    pub fn join_current(&self) -> ControlResult<Option<ExperimentRef>> {
        let cur = self.inner.exps.peek_current_experiment().map_err(io_error)?;
        match cur {
            None => Ok(None),
            Some(c) => {
                let r = ExperimentRef {
                    path: abs(self.inner.exps.layout().experiment_dir(&c.folder)),
                    folder: c.folder,
                    name: c.experiment.name,
                };
                self.inner.join(r.clone())?;
                Ok(Some(r))
            }
        }
    }

    /// Clean shutdown (SIGTERM, D20): stops the scripts (the run stays
    /// `running` on disk and resumes after the restart), flushes the records,
    /// writes a forced checkpoint with the desired outputs from before the
    /// stop, then stops the threads (leases released: outputs go safe).
    ///
    /// Lifecycle calls that are still queued are refused from the first
    /// moment on. If the lifecycle lock cannot be taken within
    /// [`SHUTDOWN_LIFE_WAIT`] (a long `join` or `stop` is running), the final
    /// checkpoint is skipped: the run resumes from the last one.
    pub fn shutdown(&self) {
        self.inner.shutdown_run(SHUTDOWN_LIFE_WAIT);
        self.stop_threads();
    }

    /// Releases every lease now, without waiting for anything but the
    /// adapters' current HAL call (outputs go safe). For a shutdown that took
    /// too long or was interrupted by a second signal; idempotent.
    pub fn release_all(&self) {
        self.inner.shutting_down.store(true, Ordering::SeqCst);
        self.inner.adapters.shutdown();
    }

    /// [`start`](ReactorControl::start) unless `by` has passed by the time the
    /// lifecycle lock is obtained (the caller has given up: C14).
    pub fn start_by(&self, by: Instant) -> ControlResult<()> {
        self.inner.start_by(Some(by))
    }

    /// Like [`start_by`](Self::start_by) for `configure`.
    pub fn configure_by(&self, config: RunConfig, by: Instant) -> ControlResult<()> {
        self.inner.configure_by(config, Some(by))
    }

    /// Like [`start_by`](Self::start_by) for `join_experiment`.
    pub fn join_by(&self, r: ExperimentRef, by: Instant) -> ControlResult<()> {
        self.inner.join_by(r, Some(by))
    }


    fn stop_threads(&self) {
        let (mh, adt) = {
            let mut t = lock(&self.threads);
            (t.0.take(), t.1.take())
        };
        self.inner.stop.store(true, Ordering::SeqCst);
        self.inner.wake.raise();
        if let Some(h) = mh {
            let _ = h.join();
        }
        self.inner.host.stop();
        if let Some(a) = adt {
            a.stop();
        }
    }
}

impl Drop for Coordinator {
    fn drop(&mut self) {
        // Crash semantics: no flush, no checkpoint.
        self.stop_threads();
    }
}

fn abs(p: PathBuf) -> String {
    std::path::absolute(&p)
        .unwrap_or(p)
        .to_string_lossy()
        .into_owned()
}

/// Records `ownership_changed` events (and marks the state dirty) from the
/// store's change hook.
fn subscribe_ownership(store: &Arc<Store>, sink: &Arc<DataSink>) {
    let prev: Mutex<BTreeMap<String, Owner>> = Mutex::new(
        RAW_RESOURCES
            .iter()
            .filter_map(|(ns, _)| store.owner_of(ns).map(|o| (ns.to_string(), o)))
            .collect(),
    );
    let sink = Arc::downgrade(sink);
    store.subscribe(Arc::new(move |ev: &StoreEvent| {
        if let StoreEvent::Owner { namespace, owner } = ev {
            let from = lock(&prev).insert(namespace.clone(), owner.clone()).unwrap_or(Owner::None);
            if let Some(s) = sink.upgrade() {
                s.event(
                    "runtime",
                    events::OWNERSHIP_CHANGED,
                    json!({"resource": namespace, "from": from.to_string(), "to": owner.to_string()}),
                );
                s.mark_dirty();
            }
        }
    }));
}

// ---------------------------------------------------------------------------
// Maintenance thread
// ---------------------------------------------------------------------------

fn maintenance(inner: Arc<Inner>, registered: std::sync::mpsc::Sender<()>) {
    let _p = inner.clock.participant("coordinator");
    let _ = registered.send(());
    let mut next_poll = inner.clock.now();
    loop {
        inner.wake.clear();
        if inner.stop.load(Ordering::SeqCst) {
            break;
        }
        let now = inner.clock.now();
        if now >= next_poll {
            inner.poll_device();
            inner.poll_trust();
            inner.refresh_name();
            next_poll = now + inner.cfg.poll_interval;
        }
        let mut deadline = next_poll;
        match inner.housekeeping() {
            None => deadline = deadline.min(now + Duration::from_millis(50)),
            Some(Some(d)) => deadline = deadline.min(d),
            Some(None) => {}
        }
        if let Some(f) = inner.sink.next_flush() {
            deadline = deadline.min(f);
        }
        if inner.stop.load(Ordering::SeqCst) {
            break;
        }
        inner
            .clock
            .wait_until(Some(deadline.max(inner.clock.now())), Some(&inner.wake));
    }
}

impl Inner {
    /// The lifecycle lock for an API call. Refuses once the shutdown began
    /// and once the caller's deadline `by` has passed: a call that waited for
    /// the lock longer than its RPC deadline (the client has been told
    /// `Timeout`) must not act afterwards (CONCURRENCY-REVIEW.md C13, C14).
    fn life_by(&self, by: Option<Instant>) -> ControlResult<MutexGuard<'_, Life>> {
        let life = lock(&self.life);
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(ControlError::Unavailable {
                message: "the reactor is shutting down".into(),
            });
        }
        if by.is_some_and(|t| Instant::now() >= t) {
            return Err(ControlError::Timeout {
                message: "the request's deadline passed while it waited for the lifecycle lock"
                    .into(),
            });
        }
        Ok(life)
    }

    fn set_run_state(&self, s: RunState) {
        self.status
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .run_state = s;
    }

    fn run_state(&self) -> RunState {
        self.status
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .run_state
            .clone()
    }

    fn device_ready(&self) -> bool {
        let st = self.status.read().unwrap_or_else(|e| e.into_inner());
        st.hal_ok
            && st
                .info
                .as_ref()
                .is_some_and(|i| i.state == ReactorState::Ready)
    }

    /// Why the device is not usable (`None` = Ready).
    fn unavailable_reason(&self) -> Option<(String, String)> {
        let st = self.status.read().unwrap_or_else(|e| e.into_inner());
        if !st.hal_ok {
            return Some(("hal_unavailable".into(), "HAL unavailable".into()));
        }
        match st.info.as_ref().map(|i| &i.state) {
            None => Some(("unknown".into(), "device not known to the HAL".into())),
            Some(ReactorState::Ready) => None,
            Some(ReactorState::Absent) => Some(("absent".into(), "device absent".into())),
            Some(ReactorState::Faulted { reason }) => {
                Some(("faulted".into(), format!("device faulted: {reason}")))
            }
        }
    }

    fn trust_now(&self) -> ClockTrust {
        *lock(&self.trust)
    }

    /// Polls the HAL: status, slot changes, heater lock, boot epoch, safety
    /// config after a reconnect.
    fn poll_device(&self) {
        let res = self.reactor.info();
        let (prev, prev_ok) = {
            let st = self.status.read().unwrap_or_else(|e| e.into_inner());
            (st.info.clone(), st.hal_ok)
        };
        match res {
            Ok(info) => {
                let mut hal_restarted = false;
                // `hal_ok` only once `health()` succeeded, so a failed call is
                // retried at the next poll (CONCURRENCY-REVIEW.md C6).
                // Every poll: a HAL restarted between two polls is only
                // visible through `started_at` (its `boot_epoch` starts at 1
                // again, and the outage may fall between polls).
                let mut health_ok = prev_ok;
                if let Ok(h) = self.hal.health() {
                    health_ok = true;
                    let mut st = self.status.write().unwrap_or_else(|e| e.into_inner());
                    let changed = st.hal_started != Some(h.started_at);
                    if changed && st.hal_started.is_some() {
                        st.reapply_pending = true;
                    }
                    st.hal_started = Some(h.started_at);
                    drop(st);
                    if changed || !prev_ok {
                        self.store.set_safety(&h.safety);
                    }
                }
                if info.state == ReactorState::Ready {
                    let mut st = self.status.write().unwrap_or_else(|e| e.into_inner());
                    hal_restarted = std::mem::take(&mut st.reapply_pending);
                }
                if info.slot.is_some() {
                    self.sink.set_slot(info.slot);
                }
                if let Some(p) = &prev {
                    if p.slot.is_some() && info.slot.is_some() && p.slot != info.slot {
                        tracing::info!(from = ?p.slot, to = ?info.slot, "device moved to another slot");
                        self.sink.event(
                            "runtime",
                            events::SLOT_CHANGED,
                            json!({"from": p.slot.map(|s| s.to_string()), "to": info.slot.map(|s| s.to_string())}),
                        );
                    }
                    if (p.boot_epoch != info.boot_epoch || hal_restarted)
                        && info.state == ReactorState::Ready
                    {
                        self.adapters.observe_boot_epoch(info.boot_epoch);
                        if hal_restarted {
                            tracing::warn!("the HAL restarted: re-applying all desired outputs");
                            self.adapters.force_reapply();
                        }
                        if lock_try(&self.life).is_none_or(|l| l.active) {
                            self.sink.event(
                                "runtime",
                                events::OUTPUTS_REAPPLIED,
                                json!({"boot_epoch": info.boot_epoch, "hal_restarted": hal_restarted}),
                            );
                        }
                    }
                    match (&p.heater_lock, &info.heater_lock) {
                        (None, Some(l)) => {
                            self.sink.alert(format!("heater locked: {:?}", l));
                            self.sink.event(
                                "hal",
                                events::HEATER_LOCKED,
                                serde_json::to_value(l).unwrap_or_default(),
                            );
                        }
                        (Some(_), None) => {
                            self.sink.event("hal", events::HEATER_UNLOCKED, json!({}));
                        }
                        _ => {}
                    }
                }
                let mut st = self.status.write().unwrap_or_else(|e| e.into_inner());
                st.info = Some(info);
                st.hal_ok = health_ok;
                st.hal_poll_failures = 0;
            }
            Err(e) => {
                let absent = matches!(e, chibio_api::hal::HalError::Absent { .. });
                let mut st = self.status.write().unwrap_or_else(|e| e.into_inner());
                if absent {
                    // The HAL answered: the device is unknown/absent.
                    st.hal_ok = true;
                    st.hal_poll_failures = 0;
                    if let Some(i) = st.info.as_mut() {
                        i.state = ReactorState::Absent;
                        i.slot = None;
                    }
                } else {
                    // Debounce (TIMING-REVIEW T25, K4): a timeout does not
                    // mean the HAL is gone, and a pause costs an alert, two
                    // event records and a checkpoint. A refused connection
                    // (`Unavailable`) means the process is gone: no delay.
                    st.hal_poll_failures = st.hal_poll_failures.saturating_add(1);
                    let gone = matches!(e, chibio_api::hal::HalError::Unavailable { .. });
                    if gone || st.hal_poll_failures >= HAL_POLL_FAILURES {
                        if st.hal_ok {
                            tracing::warn!(
                                "HAL unavailable: {e} ({} failed polls)",
                                st.hal_poll_failures
                            );
                        }
                        st.hal_ok = false;
                    } else {
                        tracing::warn!(
                            "HAL poll failed ({}/{HAL_POLL_FAILURES}): {e}",
                            st.hal_poll_failures
                        );
                    }
                }
            }
        }
    }

    /// Re-reads the readable name from `experiment.json` (at most every 30 s;
    /// the supervisor writes it, `set_reactor_name`).
    fn refresh_name(&self) {
        let now = self.clock.now();
        {
            let mut at = lock(&self.names_at);
            if at.is_some_and(|t| now.saturating_duration_since(t) < NAME_REFRESH) {
                return;
            }
            *at = Some(now);
        }
        let folder = self
            .status
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .experiment
            .as_ref()
            .map(|e| e.folder.clone());
        if let Some(f) = folder
            && let Ok(e) = self.exps.read_experiment(&f)
        {
            self.status.write().unwrap_or_else(|e| e.into_inner()).name =
                e.reactor_names.get(&self.device).cloned();
        }
    }

    /// Asks the trust source; caches the result for `clock_confirmed()`.
    fn poll_trust(&self) {
        let t = self.trust_src.trust();
        *lock(&self.trust) = t;
        self.trusted.store(t.is_trusted(), Ordering::SeqCst);
    }

    /// Device transitions, clock confirmation, flush, checkpoint. `None` if
    /// the lifecycle lock was busy (retry soon); otherwise the next
    /// checkpoint due time, if one is pending.
    fn housekeeping(&self) -> Option<Option<MonoTime>> {
        if self.shutting_down.load(Ordering::SeqCst) {
            // Nothing may start, resume or checkpoint after the final one.
            return Some(None);
        }
        let mut life = match self.life.try_lock() {
            Ok(g) => g,
            Err(TryLockError::WouldBlock) => return None,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
        };
        let ready = self.device_ready();
        match self.run_state() {
            RunState::WaitingForReactor { resume_pending } if ready => {
                if resume_pending && life.resume_pending {
                    self.do_resume(&mut life);
                } else {
                    self.set_run_state(RunState::Idle {
                        error: life.error.clone(),
                    });
                }
            }
            RunState::Idle { .. } if !ready => {
                self.set_run_state(RunState::WaitingForReactor {
                    resume_pending: false,
                });
            }
            RunState::Running if !ready => {
                let (state, reason) = self.unavailable_reason().unwrap_or_default();
                tracing::warn!("pausing the run: {reason}");
                self.host.pause();
                self.sink.alert(format!("run paused: {reason}"));
                self.sink.event(
                    "runtime",
                    events::DEVICE_UNAVAILABLE,
                    json!({"state": state, "reason": reason}),
                );
                self.set_run_state(RunState::Paused { reason });
            }
            RunState::Paused { .. } if ready => {
                let info = self
                    .status
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .info
                    .clone();
                tracing::info!("device ready again: resuming the run");
                self.sink.event(
                    "runtime",
                    events::DEVICE_READY,
                    json!({
                        "slot": info.as_ref().and_then(|i| i.slot).map(|s| s.to_string()),
                        "boot_epoch": info.as_ref().map(|i| i.boot_epoch),
                    }),
                );
                self.host.resume();
                self.set_run_state(RunState::Running);
            }
            _ => {}
        }

        // Clock confirmation (§5.5).
        let t = self.trust_now();
        if t.is_trusted() && self.sink.stream().is_some_and(|s| s.tentative()) {
            if let Some(c) = self.sink.confirm(trust::confirmation_source(t)) {
                tracing::info!(gap_s = c.gap_s, segments = ?c.segments, "clock confirmed: experiment time corrected");
                self.host.shift_exp_time(c.gap_s);
                self.sink.mark_dirty();
            }
        }

        if let Err(e) = self.sink.flush_if_due() {
            tracing::error!("flushing records: {e}");
        }

        // Rate-limited checkpoint.
        let mut next = None;
        if self.sink.is_dirty() && life.run.is_some() {
            let due = life.run.as_ref().is_some_and(|r| r.ckpt.is_due());
            if due {
                self.persist(&mut life, false, None);
            } else if let Some(t) = life.run.as_ref().and_then(|r| r.last_ckpt_mono) {
                next = Some(t + self.cfg.storage.checkpoint_interval());
            }
        }
        Some(next)
    }

    // -----------------------------------------------------------------------
    // Joining and leaving
    // -----------------------------------------------------------------------

    fn layout(&self) -> &Layout {
        self.exps.layout()
    }

    pub(crate) fn join(&self, r: ExperimentRef) -> ControlResult<()> {
        self.join_by(r, None)
    }

    pub(crate) fn join_by(&self, r: ExperimentRef, by: Option<Instant>) -> ControlResult<()> {
        let mut life = self.life_by(by)?;
        if life
            .experiment
            .as_ref()
            .is_some_and(|e| e.folder == r.folder)
        {
            return Ok(());
        }
        if life.active {
            return Err(ControlError::InvalidState {
                message: "a run of another experiment is active; leave it first".into(),
            });
        }
        let file = self.exps.read_experiment(&r.folder).map_err(|e| match e {
            StorageError::NotFound(_) => ControlError::NotFound {
                what: format!("experiment {}", r.folder),
            },
            e => io_error(e),
        })?;
        if file.ended.is_some() {
            return Err(ControlError::InvalidArgument {
                message: format!("experiment {} has ended", r.folder),
            });
        }
        if life.experiment.is_some() {
            self.leave_locked(&mut life);
        }
        self.exps
            .cleanup_device_tmp(&r.folder, &self.device)
            .map_err(io_error)?;
        tracing::info!(experiment = %r.folder, "joining experiment");
        life.experiment = Some(r.clone());
        life.error = None;
        let rf = match self.exps.read_reactor(&r.folder, &self.device) {
            Ok(rf) => rf,
            Err(e) => {
                life.error = Some(format!("reactor.json: {e}"));
                None
            }
        };
        let mut resume = false;
        if let Some(rf) = rf {
            match self.open_existing(&r.folder, rf, &mut life) {
                Ok(run) => {
                    resume = run
                        .loaded
                        .as_ref()
                        .is_some_and(|c| c.run.lifecycle == PersistedLifecycle::Running);
                    life.run = Some(run);
                }
                Err(msg) => {
                    tracing::error!("the run of this device cannot be resumed: {msg}");
                    self.sink.alert(msg.clone());
                    life.error = Some(msg);
                }
            }
        }
        life.resume_pending = resume;
        {
            let mut st = self.status.write().unwrap_or_else(|e| e.into_inner());
            st.experiment = Some(r);
            st.joined = life.run.as_ref().is_some_and(|run| run.reactor.is_some());
            st.run_config = life.config.clone();
            st.name = file.reactor_names.get(&self.device).cloned();
            st.run_state = RunState::WaitingForReactor {
                resume_pending: resume,
            };
        }
        drop(life);
        self.wake.raise();
        Ok(())
    }

    /// Opens an existing run: verifies the snapshot, loads the scripts and
    /// the checkpoint, opens the packet writer (with recovery), restores
    /// calibration, rebuilds history, tail and corrections.
    fn open_existing(&self, folder: &str, rf: ReactorFile, life: &mut Life) -> Result<Run, String> {
        self.exps
            .verify_snapshot(folder, &self.device, &rf)
            .map_err(|e| format!("script snapshot: {e}"))?;
        let mut pairs = Vec::new();
        let mut specs = Vec::new();
        for s in &rf.scripts {
            let src = self
                .exps
                .read_script(folder, &self.device, s)
                .map_err(|e| format!("script {}: {e}", s.name))?;
            let source = match s.origin.strip_prefix("library:") {
                Some(p) => ApiScriptSource::Library {
                    path: p.to_string(),
                },
                None => ApiScriptSource::Inline { code: src.clone() },
            };
            specs.push(ScriptSpec {
                name: s.name.clone(),
                source,
            });
            pairs.push((s.name.clone(), src));
        }
        self.host
            .load(&pairs)
            .map_err(|e| format!("loading the snapshotted scripts: {e}"))?;
        life.config = Some(RunConfig {
            scripts: specs,
            initial_values: rf.initial_values.clone(),
        });

        let layout = self.layout().clone();
        let state_dir = layout.checkpoint_dir(folder, &self.device);
        let hashes = ExperimentStore::script_hashes(&rf);
        let io = self.exps.io().clone();
        let (loaded, ck_fallbacks) = match CheckpointLoader::load(
            &io,
            &state_dir,
            &self.device,
            folder,
            Some(&hashes),
            &self.cfg.storage,
        ) {
            Ok(LoadOutcome::Fresh) => (None, Vec::new()),
            Ok(LoadOutcome::Loaded {
                checkpoint,
                fallbacks,
            }) => (Some(*checkpoint), fallbacks),
            Err(StorageError::NoValidCheckpoint { errors }) => {
                return Err(format!(
                    "no valid checkpoint ({}); not resuming, directories left for inspection",
                    errors
                        .iter()
                        .map(|(s, e)| format!("{s}: {e}"))
                        .collect::<Vec<_>>()
                        .join("; ")
                ));
            }
            Err(e) => return Err(format!("loading checkpoints: {e}")),
        };
        let min_seq = loaded.as_ref().map(|c| c.run.last_flushed_seq).unwrap_or(0);
        let data_dir = layout.data_dir(folder, &self.device);
        let (writer, report) = RecordWriter::open(
            io.clone(),
            data_dir.clone(),
            folder,
            self.device.clone(),
            self.cfg.storage.clone(),
            self.clock.clone(),
            min_seq,
        )
        .map_err(|e| format!("opening the data packets: {e}"))?;
        let all = RecordReader::new(data_dir, folder, self.device.clone()).read_all();
        let corrections = ClockCorrections::from_records(&all.records);
        let max_segment = all.records.iter().map(|r| r.segment).max();
        let last_rec: Option<&Record> = all.records.last();

        let mut pending = Vec::new();
        for f in &ck_fallbacks {
            let msg = format!(
                "checkpoint {} was invalid ({}); resumed from {}",
                f.bad_seq, f.error, f.used_seq
            );
            tracing::warn!("{msg}");
            self.sink.alert(msg);
            pending.push((
                events::CHECKPOINT_FALLBACK.to_string(),
                json!({"bad_seq": f.bad_seq, "used_seq": f.used_seq, "error": f.error}),
            ));
        }
        for d in &report.fallbacks {
            let msg = format!(
                "data packet {} version {} was unreadable; records after seq {} lost",
                d.packet, d.bad_version, d.lost_after_seq
            );
            tracing::warn!("{msg}");
            self.sink.alert(msg);
            pending.push((
                events::DATA_FALLBACK.to_string(),
                json!({"packet": d.packet, "bad_version": d.bad_version, "used_version": d.used_version,
                       "lost_after_seq": d.lost_after_seq}),
            ));
        }
        for p in &report.problems {
            tracing::error!("data packet {}: {}", p.file, p.error);
            self.sink
                .alert(format!("data packet {}: {}", p.file, p.error));
        }

        let (history, base, unresolved) = match &loaded {
            Some(cp) => {
                let mut h = cp.history.points.clone();
                for r in all
                    .records
                    .iter()
                    .filter(|r| r.seq > cp.run.last_flushed_seq)
                {
                    if let Some(p) = history::point_of(r, Some(&corrections)) {
                        history::push_replayed(&mut h, p);
                    }
                }
                let base = Base {
                    elapsed_s: cp.run.elapsed_s,
                    last_commit_wall: cp.run.last_commit_wall,
                    segment: cp.run.segment,
                    tentative: cp.run.segment_tentative,
                };
                (h, Some(base), cp.run.unresolved_segments.clone())
            }
            None => {
                let mut h = Vec::new();
                for r in &all.records {
                    if let Some(p) = history::point_of(r, Some(&corrections)) {
                        history::push(&mut h, p);
                    }
                }
                let base = last_rec.map(|r| Base {
                    elapsed_s: r.t_exp,
                    last_commit_wall: r.t_wall,
                    segment: r.segment,
                    tentative: r.t_tentative && corrections.gap_s(r.segment).is_none(),
                });
                (h, base, Vec::new())
            }
        };
        let tail: Vec<Record> = all
            .records
            .iter()
            .rev()
            .take(sink::TAIL_LEN)
            .rev()
            .cloned()
            .collect();
        self.sink.attach(writer, history, tail, corrections);

        // Calibration and pump/LED configuration survive while idle.
        if let Some(cp) = &loaded {
            for (n, v) in &cp.vars.values {
                if let Ok(m) = self.store.meta(n.as_str())
                    && matches!(m.kind, VarKind::Calibration | VarKind::RawConfig)
                {
                    let _ = self.store.write(n.as_str(), v.clone(), Writer::Runtime);
                }
            }
        }

        let ckpt = CheckpointWriter::new(
            io,
            state_dir,
            self.device.clone(),
            folder.to_string(),
            self.cfg.storage.clone(),
            self.clock.clone(),
        )
        .map_err(|e| format!("checkpoint directory: {e}"))?;
        Ok(Run {
            reactor: Some(rf),
            ckpt,
            fallback: !ck_fallbacks.is_empty() || !report.fallbacks.is_empty(),
            loaded,
            base,
            max_segment,
            data_seq: report.last_seq_in_packets,
            pending,
            unresolved,
            last_ckpt_mono: None,
        })
    }

    /// A new run (first start): checkpoint and data directories.
    fn open_fresh(&self, folder: &str) -> ControlResult<Run> {
        let layout = self.layout().clone();
        let io = self.exps.io().clone();
        let (writer, report) = RecordWriter::open(
            io.clone(),
            layout.data_dir(folder, &self.device),
            folder,
            self.device.clone(),
            self.cfg.storage.clone(),
            self.clock.clone(),
            0,
        )
        .map_err(io_error)?;
        self.sink
            .attach(writer, Vec::new(), Vec::new(), ClockCorrections::default());
        let ckpt = CheckpointWriter::new(
            io,
            layout.checkpoint_dir(folder, &self.device),
            self.device.clone(),
            folder.to_string(),
            self.cfg.storage.clone(),
            self.clock.clone(),
        )
        .map_err(io_error)?;
        Ok(Run {
            reactor: None,
            ckpt,
            loaded: None,
            base: None,
            max_segment: None,
            data_seq: report.last_seq_in_packets,
            pending: Vec::new(),
            fallback: false,
            unresolved: Vec::new(),
            last_ckpt_mono: None,
        })
    }

    pub(crate) fn leave(&self) -> ControlResult<()> {
        self.leave_by(None)
    }

    pub(crate) fn leave_by(&self, by: Option<Instant>) -> ControlResult<()> {
        let mut life = self.life_by(by)?;
        self.leave_locked(&mut life);
        Ok(())
    }

    fn leave_locked(&self, life: &mut Life) {
        if life.experiment.is_none() {
            return;
        }
        if life.active {
            self.stop_locked(life, "experiment_end");
        } else if life.run.is_some() && (self.sink.stream().is_some() || self.sink.is_dirty()) {
            self.persist(life, true, None);
        }
        if let Err(e) = self.sink.flush() {
            tracing::error!("final flush: {e}");
        }
        self.sink.detach();
        self.host.unload();
        tracing::info!("left the experiment");
        *life = Life::default();
        let ready = self.device_ready();
        let mut st = self.status.write().unwrap_or_else(|e| e.into_inner());
        st.experiment = None;
        st.joined = false;
        st.run_config = None;
        st.name = None;
        st.last_checkpoint = None;
        st.run_state = if ready {
            RunState::Idle { error: None }
        } else {
            RunState::WaitingForReactor {
                resume_pending: false,
            }
        };
    }

    // -----------------------------------------------------------------------
    // Start, stop, resume
    // -----------------------------------------------------------------------

    /// Opens the stream for a start/resume (see the module docs on time).
    /// Returns `(gap_s, zero_gap_unconfirmed)`.
    fn go_live(&self, run: &mut Run) -> (Option<f64>, bool) {
        let now = self.clock.now();
        if self.sink.stream().is_some() {
            self.sink.with_stream(|s| {
                s.segment += 1;
                let seg = s.segment;
                if let Some(a) = s.anchor.as_mut() {
                    a.segments.push(seg);
                }
            });
            return (None, false);
        }
        let mut unresolved_now = None;
        let (stream, gap, unconfirmed) = match run.base.clone() {
            None => {
                let seg = run.max_segment.map(|m| m + 1).unwrap_or(0);
                (
                    Stream {
                        mono_base: now,
                        base_exp: 0.0,
                        segment: seg,
                        anchor: None,
                    },
                    None,
                    false,
                )
            }
            Some(b) => {
                let seg = b.segment.max(run.max_segment.unwrap_or(0)) + 1;
                let trusted = self.trust_now().is_trusted();
                let wall = self.clock.wall();
                if trusted && !b.tentative && wall >= b.last_commit_wall {
                    let gap = wall.seconds_since(b.last_commit_wall);
                    (
                        Stream {
                            mono_base: now,
                            base_exp: b.elapsed_s + gap,
                            segment: seg,
                            anchor: None,
                        },
                        Some(gap),
                        false,
                    )
                } else {
                    if b.tentative && !run.unresolved.contains(&b.segment) {
                        unresolved_now = Some(b.segment);
                        run.unresolved.push(b.segment);
                    }
                    let anchor = Anchor {
                        mono: now,
                        wall_before: b.last_commit_wall,
                        segments: vec![seg],
                    };
                    (
                        Stream {
                            mono_base: now,
                            base_exp: b.elapsed_s,
                            segment: seg,
                            anchor: Some(anchor),
                        },
                        None,
                        true,
                    )
                }
            }
        };
        self.sink.set_stream(Some(stream));
        if let Some(s) = unresolved_now {
            self.sink.unresolved(s);
        }
        for (ev, data) in std::mem::take(&mut run.pending) {
            self.sink.event("runtime", &ev, data);
        }
        (gap, unconfirmed)
    }

    fn restore_from(&self, cp: &LoadedCheckpoint, keep_failed: bool) -> RestoreData {
        RestoreData {
            states: cp
                .script_state
                .iter()
                .map(|(k, v)| (k.clone(), v.state.clone()))
                .collect(),
            timers: cp.run.timers.clone(),
            failed: if keep_failed {
                cp.run
                    .scripts
                    .iter()
                    .filter_map(|(k, v)| match v {
                        PersistedScriptState::Failed { error } => Some((k.clone(), error.clone())),
                        PersistedScriptState::Active => None,
                    })
                    .collect()
            } else {
                BTreeMap::new()
            },
            values: cp.vars.values.clone(),
        }
    }

    fn reclaim_manual(&self, cp: &LoadedCheckpoint) {
        for ns in &cp.run.manual_owned {
            if let Err(e) = self.store.claim(&[ns.as_str()], &Owner::Manual) {
                tracing::warn!("re-claiming {ns} for manual control: {e}");
            }
        }
    }

    /// Resumes a persisted running run (maintenance thread, device Ready).
    fn do_resume(&self, life: &mut Life) {
        life.resume_pending = false;
        let Some(run) = life.run.as_mut() else {
            self.set_run_state(RunState::Idle {
                error: life.error.clone(),
            });
            return;
        };
        let Some(cp) = run.loaded.clone() else {
            self.set_run_state(RunState::Idle { error: None });
            return;
        };
        let (gap, unconfirmed) = self.go_live(run);
        let data_seq = run.data_seq;
        let fallback = run.fallback;
        tracing::info!(gap_s = ?gap, unconfirmed, checkpoint = cp.seq, "resuming the run");
        self.sink.event(
            "runtime",
            events::RESUME,
            json!({"checkpoint_seq": cp.seq, "data_seq": data_seq, "gap_s": gap, "fallback": fallback}),
        );
        self.reclaim_manual(&cp);
        self.sink.set_samples(true);
        let t_exp = self.sink.t_exp().unwrap_or(0.0);
        let res = self.host.start(StartOptions {
            t_exp,
            initial_values: BTreeMap::new(),
            restore: Some(self.restore_from(&cp, true)),
            clock_unconfirmed: unconfirmed,
        });
        match res {
            Ok(()) => {
                run.loaded = None;
                run.base = None;
                life.host_started = true;
                life.active = true;
                self.set_run_state(RunState::Running);
                self.persist(life, true, None);
            }
            Err(e) => {
                let msg = format!("resume failed: {e}");
                tracing::error!("{msg}");
                self.sink.alert(msg.clone());
                self.sink.set_samples(false);
                life.error = Some(msg.clone());
                self.set_run_state(RunState::Idle { error: Some(msg) });
            }
        }
    }

    fn resolve_sources(&self, config: &RunConfig) -> ControlResult<Vec<ScriptSource>> {
        let mut out = Vec::new();
        for s in &config.scripts {
            let (origin, source) = match &s.source {
                ApiScriptSource::Inline { code } => ("inline".to_string(), code.clone()),
                ApiScriptSource::Library { path } => {
                    let p = Path::new(path);
                    if p.is_absolute() || p.components().any(|c| !matches!(c, Component::Normal(_)))
                    {
                        return Err(ControlError::InvalidArgument {
                            message: format!(
                                "script {}: library path {path:?} must be relative, without '..'",
                                s.name
                            ),
                        });
                    }
                    let full = self.cfg.script_dir.join(p);
                    let code =
                        std::fs::read_to_string(&full).map_err(|e| ControlError::Script {
                            script: s.name.clone(),
                            message: format!("reading {}: {e}", full.display()),
                        })?;
                    (format!("library:{path}"), code)
                }
            };
            out.push(ScriptSource {
                name: s.name.clone(),
                origin,
                source,
            });
        }
        Ok(out)
    }

    pub(crate) fn configure(&self, config: RunConfig) -> ControlResult<()> {
        self.configure_by(config, None)
    }

    pub(crate) fn configure_by(&self, config: RunConfig, by: Option<Instant>) -> ControlResult<()> {
        let mut life = self.life_by(by)?;
        if life.active {
            return Err(ControlError::InvalidState {
                message: "cannot configure while the run is active".into(),
            });
        }
        if life.run.as_ref().is_some_and(|r| r.reactor.is_some()) {
            return Err(ControlError::InvalidState {
                message: "the scripts are fixed after the first start in this experiment".into(),
            });
        }
        let sources = self.resolve_sources(&config)?;
        let pairs: Vec<(String, String)> = sources
            .iter()
            .map(|s| (s.name.clone(), s.source.clone()))
            .collect();
        self.host.validate(&pairs)?;
        life.config = Some(config.clone());
        self.status
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .run_config = Some(config);
        Ok(())
    }

    pub(crate) fn start(&self) -> ControlResult<()> {
        self.start_by(None)
    }

    pub(crate) fn start_by(&self, by: Option<Instant>) -> ControlResult<()> {
        let mut life = self.life_by(by)?;
        let exp = life.experiment.clone().ok_or(ControlError::NoExperiment)?;
        match self.run_state() {
            RunState::Running | RunState::Paused { .. } => return Ok(()),
            RunState::Stopping => {
                return Err(ControlError::InvalidState {
                    message: "the run is stopping".into(),
                });
            }
            _ => {}
        }
        if !self.device_ready() {
            let why = self
                .unavailable_reason()
                .map(|(_, r)| r)
                .unwrap_or_default();
            return Err(ControlError::InvalidState {
                message: format!("device not ready: {why}"),
            });
        }
        if let Some(e) = &life.error {
            return Err(ControlError::InvalidState { message: e.clone() });
        }
        let first = life.run.as_ref().is_none_or(|r| r.reactor.is_none());
        if first {
            self.first_start(&mut life, &exp)?;
        } else {
            self.restart(&mut life)?;
        }
        Ok(())
    }

    fn first_start(&self, life: &mut Life, exp: &ExperimentRef) -> ControlResult<()> {
        if !self.trust_now().is_trusted() {
            return Err(ControlError::ClockUnconfirmed);
        }
        let config = life.config.clone().unwrap_or_else(RunConfig::standard);
        let sources = self.resolve_sources(&config)?;
        let pairs: Vec<(String, String)> = sources
            .iter()
            .map(|s| (s.name.clone(), s.source.clone()))
            .collect();
        let infos = self.host.load(&pairs)?;
        if life.run.is_none() {
            life.run = Some(self.open_fresh(&exp.folder)?);
        }
        let run = life.run.as_mut().expect("opened above");
        let (_, _) = self.go_live(run);
        self.sink.set_samples(true);
        let scripts: BTreeMap<String, String> = infos
            .iter()
            .map(|i| (i.name.clone(), i.sha256.clone()))
            .collect();
        self.sink.event(
            "runtime",
            events::START,
            json!({"scripts": scripts, "initial_values": config.initial_values}),
        );
        let t_exp = self.sink.t_exp().unwrap_or(0.0);
        if let Err(e) = self.host.start(StartOptions {
            t_exp,
            initial_values: config.initial_values.clone(),
            restore: None,
            clock_unconfirmed: false,
        }) {
            self.sink.discard_pending();
            return Err(e);
        }
        let rf = match self.exps.write_reactor_snapshot(
            &exp.folder,
            &self.device,
            self.clock.wall(),
            &sources,
            config.initial_values.clone(),
        ) {
            Ok(rf) => rf,
            Err(e) => {
                self.host.stop();
                self.sink.discard_pending();
                return Err(io_error(e));
            }
        };
        tracing::info!(experiment = %exp.folder, "first start in this experiment");
        run.reactor = Some(rf);
        life.config = Some(config.clone());
        life.host_started = true;
        life.active = true;
        {
            let mut st = self.status.write().unwrap_or_else(|e| e.into_inner());
            st.joined = true;
            st.run_config = Some(config);
            st.run_state = RunState::Running;
        }
        self.persist(life, true, None);
        Ok(())
    }

    fn restart(&self, life: &mut Life) -> ControlResult<()> {
        let host_started = life.host_started;
        let run = life.run.as_mut().ok_or_else(|| ControlError::Internal {
            message: "no run".into(),
        })?;
        let restore = if host_started {
            let mut r = self.host.snapshot();
            r.failed.clear();
            r
        } else if let Some(cp) = &run.loaded {
            self.reclaim_manual(cp);
            self.restore_from(cp, false)
        } else {
            RestoreData::default()
        };
        let (gap, unconfirmed) = self.go_live(run);
        let hashes = run
            .reactor
            .as_ref()
            .map(ExperimentStore::script_hashes)
            .unwrap_or_default();
        self.sink.set_samples(true);
        self.sink.event(
            "runtime",
            events::START,
            json!({"scripts": hashes, "initial_values": {}, "gap_s": gap}),
        );
        let t_exp = self.sink.t_exp().unwrap_or(0.0);
        if let Err(e) = self.host.start(StartOptions {
            t_exp,
            initial_values: BTreeMap::new(),
            restore: Some(restore),
            clock_unconfirmed: unconfirmed,
        }) {
            self.sink.set_samples(false);
            self.sink.event(
                "runtime",
                events::STOP,
                json!({"reason": "start_failed", "error": e.to_string()}),
            );
            return Err(e);
        }
        run.loaded = None;
        run.base = None;
        life.host_started = true;
        life.active = true;
        life.resume_pending = false;
        self.set_run_state(RunState::Running);
        self.persist(life, true, None);
        Ok(())
    }

    pub(crate) fn stop(&self, reason: &str) -> ControlResult<()> {
        self.stop_by(reason, None)
    }

    pub(crate) fn stop_by(&self, reason: &str, by: Option<Instant>) -> ControlResult<()> {
        let mut life = self.life_by(by)?;
        self.stop_locked(&mut life, reason);
        Ok(())
    }

    fn stop_locked(&self, life: &mut Life, reason: &str) {
        if !life.active {
            if life.resume_pending {
                self.cancel_resume(life);
            }
            return;
        }
        self.set_run_state(RunState::Stopping);
        self.host.stop();
        self.sink.set_samples(false);
        self.sink
            .event("runtime", events::STOP, json!({"reason": reason}));
        life.active = false;
        let ready = self.device_ready();
        self.set_run_state(if ready {
            RunState::Idle { error: None }
        } else {
            RunState::WaitingForReactor {
                resume_pending: false,
            }
        });
        self.persist(life, true, None);
    }

    /// `stop` while a resume is pending (the device was not Ready yet): the
    /// run stays stopped. The checkpoint is rewritten as idle, so a restart
    /// does not resume it either (CONCURRENCY-REVIEW.md C3).
    fn cancel_resume(&self, life: &mut Life) {
        life.resume_pending = false;
        tracing::info!("stop: the pending resume is cancelled");
        if let Some(cp) = life.run.as_mut().and_then(|r| r.loaded.as_mut()) {
            cp.run.lifecycle = PersistedLifecycle::Idle;
        }
        let ready = self.device_ready();
        self.set_run_state(if ready {
            RunState::Idle {
                error: life.error.clone(),
            }
        } else {
            RunState::WaitingForReactor {
                resume_pending: false,
            }
        });
        self.persist(life, true, None);
    }

    fn shutdown_run(&self, wait: Duration) {
        self.shutting_down.store(true, Ordering::SeqCst);
        // Bounded: a `join` (reading the packets), a `start` (compiling) or a
        // `stop` joining a script in a HAL call may hold the lock.
        let t0 = Instant::now();
        let mut life = loop {
            if let Some(g) = lock_try(&self.life) {
                break g;
            }
            if t0.elapsed() >= wait {
                tracing::error!(
                    "shutdown: the lifecycle lock is still busy after {wait:?}; \
                     no final checkpoint (the run resumes from the last one)"
                );
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        if life.active {
            // Keep the desired outputs and the manual ownership for the resume.
            let values = self.store.persisted_values();
            let manual = manual_owned(&self.store);
            self.set_run_state(RunState::Stopping);
            self.host.stop();
            self.sink.set_samples(false);
            self.sink
                .event("runtime", events::STOP, json!({"reason": "shutdown"}));
            // Still `running` on disk: the run resumes after the restart.
            self.persist(&mut life, true, Some((values, manual)));
        } else if life.run.is_some() && (self.sink.stream().is_some() || self.sink.is_dirty()) {
            self.persist(&mut life, true, None);
        }
        if let Err(e) = self.sink.flush() {
            tracing::error!("final flush: {e}");
        }
    }

    // -----------------------------------------------------------------------
    // Checkpoints
    // -----------------------------------------------------------------------

    /// Flush → payload → write. `over`: values and manual ownership to store
    /// instead of the current ones (shutdown).
    fn persist(
        &self,
        life: &mut Life,
        force: bool,
        over: Option<(BTreeMap<VarName, Value>, Vec<String>)>,
    ) {
        if let Err(e) = self.sink.flush() {
            tracing::error!("flushing records before a checkpoint: {e}");
            self.sink.alert(format!("writing data failed: {e}"));
        }
        let active = life.active;
        let host_started = life.host_started;
        let Some(run) = life.run.as_mut() else { return };
        self.sink.take_dirty();
        let payload = match self.payload(run, active, host_started, over) {
            Some(p) => p,
            None => return,
        };
        match run.ckpt.write(&payload, force) {
            Ok(WriteOutcome::Written { seq }) => {
                run.last_ckpt_mono = Some(self.clock.now());
                self.status
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .last_checkpoint = Some(CheckpointInfo {
                    seq,
                    at: self.clock.wall(),
                });
                if let Some(cp) = run.loaded.as_mut() {
                    // An idle run written without a live stream: keep the
                    // loaded state in step with what is on disk.
                    cp.vars = payload.vars.clone();
                }
            }
            Ok(WriteOutcome::RateLimited) => self.sink.mark_dirty(),
            Err(e) => {
                tracing::error!("writing a checkpoint: {e}");
                self.sink.alert(format!("writing a checkpoint failed: {e}"));
                self.sink.mark_dirty();
            }
        }
    }

    fn payload(
        &self,
        run: &Run,
        active: bool,
        host_started: bool,
        over: Option<(BTreeMap<VarName, Value>, Vec<String>)>,
    ) -> Option<CheckpointPayload> {
        let script_hashes = run.reactor.as_ref().map(ExperimentStore::script_hashes)?;
        let names: Vec<String> = script_hashes.keys().cloned().collect();
        let lifecycle = if active {
            PersistedLifecycle::Running
        } else {
            PersistedLifecycle::Idle
        };
        let history = HistoryFile {
            schema: SCHEMA_VERSION,
            points: self.sink.history(),
        };
        let (over_values, over_manual) = match over {
            Some((v, m)) => (Some(v), Some(m)),
            None => (None, None),
        };
        let manual = over_manual.unwrap_or_else(|| manual_owned(&self.store));
        let last_flushed_seq = self.sink.last_flushed_seq();
        let state_files =
            |states: &BTreeMap<String, serde_json::Map<String, serde_json::Value>>| {
                states
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            ScriptStateFile {
                                schema: SCHEMA_VERSION,
                                script: k.clone(),
                                state: v.clone(),
                            },
                        )
                    })
                    .collect::<BTreeMap<_, _>>()
            };
        match self.sink.now() {
            Some((t_wall, t_exp, tentative, segment)) if host_started => {
                let snap = self.host.snapshot();
                let values = over_values.unwrap_or(snap.values.clone());
                Some(CheckpointPayload {
                    run: RunCheckpoint {
                        schema: SCHEMA_VERSION,
                        lifecycle,
                        elapsed_s: t_exp,
                        last_commit_wall: t_wall,
                        last_commit_trusted: !tentative,
                        segment,
                        segment_tentative: tentative,
                        unresolved_segments: run.unresolved.clone(),
                        last_flushed_seq,
                        timers: snap.timers.clone(),
                        scripts: snap.persisted_scripts(&names),
                        manual_owned: manual,
                    },
                    vars: VarsFile {
                        schema: SCHEMA_VERSION,
                        values,
                    },
                    history,
                    script_state: state_files(&snap.states),
                    script_hashes,
                })
            }
            _ => {
                // Not started in this process: carry the loaded checkpoint
                // over, with the current calibration/configuration values.
                let cp = run.loaded.as_ref()?;
                let mut values = cp.vars.values.clone();
                for (n, v) in self.store.persisted_values() {
                    if let Ok(m) = self.store.meta(n.as_str())
                        && matches!(m.kind, VarKind::Calibration | VarKind::RawConfig)
                    {
                        values.insert(n, v);
                    }
                }
                // The lifecycle stays as loaded: only a start makes the run
                // live, and a pending resume must survive this checkpoint.
                let mut r = cp.run.clone();
                r.last_flushed_seq = r.last_flushed_seq.max(last_flushed_seq);
                Some(CheckpointPayload {
                    run: r,
                    vars: VarsFile {
                        schema: SCHEMA_VERSION,
                        values,
                    },
                    history,
                    script_state: cp.script_state.clone(),
                    script_hashes,
                })
            }
        }
    }
}

fn lock_try<T>(m: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match m.try_lock() {
        Ok(g) => Some(g),
        Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

fn manual_owned(store: &Store) -> Vec<String> {
    RAW_RESOURCES
        .iter()
        .map(|(n, _)| n.to_string())
        .filter(|n| store.owner_of(n) == Some(Owner::Manual))
        .collect()
}
