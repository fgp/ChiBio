//! `SimBackend`: the simulated [`Backend`] / [`SlotBackend`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chibio_api::backend::{
    Backend, BackendError, PumpDrive, ShotResult, SlotBackend, SlotInit, SpectrumShot, TempSensor,
};
use chibio_api::hal::{BackendKind, BusHealth, BusState, LedVersion};
use chibio_api::ids::{Band, DeviceId, Output, PumpId, Slot};
use chibio_clock::{Clock, MonoTime, Signal, WaitOutcome};

use crate::faults::{ActiveHang, FailKind, FailSpec, HangSpec, OpKind, ReactorFaults, SensorFault, SlotFaults, SpectrumFault};
use crate::physics::{PhysicsParams, ReactorState, output_index, pump_index};
use crate::rng::Rng;

/// A bus jam is reported as `Degraded` for this long after the last one.
const JAM_DEGRADED_FOR: Duration = Duration::from_secs(5);
/// Unusable for longer than this is a `Fault` (legacy `bus_fault_after`).
const BUS_FAULT_AFTER: Duration = Duration::from_secs(10);

/// Identifies one simulated reactor (the physical device), independent of the
/// slot it currently sits in and of its (possibly duplicated) device ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ReactorKey(pub usize);

/// Description of one simulated reactor.
#[derive(Clone, Debug)]
pub struct ReactorConfig {
    /// The ID read from the IR thermometer; `None` = generated from the seed
    /// and the slot (same shape as real IDs: concatenated decimal words).
    pub id: Option<DeviceId>,
    pub led_version: LedVersion,
    /// Initial culture density (OD). Default 0: a blank vial (medium only,
    /// no growth: logistic growth from 0 stays 0), as on the real device
    /// when the zero is calibrated. Inoculate later with
    /// [`SimBackend::set_od`] / `HalAdmin::sim_set_od`.
    pub initial_od: f64,
    /// Initial temperature (°C); `None` = ambient.
    pub initial_temp_c: Option<f64>,
    pub physics: PhysicsParams,
}

impl Default for ReactorConfig {
    fn default() -> Self {
        ReactorConfig {
            id: None,
            led_version: LedVersion::V1,
            initial_od: 0.0,
            initial_temp_c: None,
            physics: PhysicsParams::default(),
        }
    }
}

impl ReactorConfig {
    /// Default config with this ID.
    pub fn with_id(id: &str) -> Self {
        ReactorConfig { id: Some(DeviceId::new(id).expect("valid device id")), ..Default::default() }
    }
}

/// A snapshot of the simulation's ground truth for one reactor, for tests.
#[derive(Clone, Debug, PartialEq)]
pub struct ReactorSnapshot {
    pub key: ReactorKey,
    pub id: DeviceId,
    pub led_version: LedVersion,
    pub od: f64,
    pub volume_ml: f64,
    /// Vial temperature (what the IR thermometer measures).
    pub temp_c: f64,
    pub board_c: f64,
    pub ext_c: f64,
    pub ambient_c: f64,
    pub powered: bool,
    pub pumps: [PumpDrive; 4],
}

/// Watchdog pin bookkeeping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WatchdogStats {
    pub level: bool,
    pub rising_edges: u64,
    pub falling_edges: u64,
    /// Calls to `set_watchdog_pin`, edges or not.
    pub calls: u64,
    /// Clock time of the last level change.
    pub last_edge: Option<MonoTime>,
}

/// Builder for [`SimBackend`].
pub struct SimBuilder {
    clock: Arc<dyn Clock>,
    seed: u64,
    reactors: Vec<(Slot, ReactorConfig)>,
    nominal_latency: bool,
    watchdog_trip: Option<Duration>,
}

impl SimBuilder {
    /// A builder on `clock` with seed 0, no reactors, no operation latency.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        SimBuilder { clock, seed: 0, reactors: Vec::new(), nominal_latency: false, watchdog_trip: None }
    }

    /// Seed of all noise and generated IDs.
    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = seed;
        self
    }

    /// Plugs a reactor into `slot`.
    pub fn reactor(mut self, slot: Slot, cfg: ReactorConfig) -> Self {
        self.reactors.push((slot, cfg));
        self
    }

    /// Plugs default reactors (generated IDs) into the given slots.
    pub fn reactors(mut self, slots: &[Slot]) -> Self {
        for s in slots {
            self.reactors.push((*s, ReactorConfig::default()));
        }
        self
    }

    /// Plugs default reactors into slots `M0..M(n-1)`.
    pub fn first_n(self, n: usize) -> Self {
        let slots: Vec<Slot> = Slot::ALL.iter().copied().take(n).collect();
        self.reactors(&slots)
    }

    /// When `true`, operations take their nominal real-hardware durations on
    /// the clock (probe 5 ms, init 1.5 s, spectrum `(steps+1)·2.78 ms + 0.2 s`,
    /// …). Off by default: the operations are instantaneous. Needs a clock
    /// that can wait (system clock, or a virtual clock with a participant).
    pub fn nominal_latency(mut self, on: bool) -> Self {
        self.nominal_latency = on;
        self
    }

    /// Models the hardware watchdog (off by default, i.e. the reactors are
    /// always powered): when the watchdog pin has not changed level for
    /// `trip`, every reactor loses power (outputs off, heater off, every
    /// operation on an occupied slot jams the bus) until the pin toggles
    /// again; then the chips come back reset (`power_lost` true). Measured on
    /// the device: ≈ 1.5–1.9 s.
    pub fn watchdog_powers_reactors(mut self, trip: Duration) -> Self {
        self.watchdog_trip = Some(trip);
        self
    }

    /// Builds the backend.
    ///
    /// # Panics
    /// If two reactors are put into the same slot.
    pub fn build(self) -> SimBackend {
        let now = self.clock.now();
        let mut world = World {
            clock: self.clock.clone(),
            seed: self.seed,
            nominal_latency: self.nominal_latency,
            reactors: Vec::new(),
            slot_of: [None; 8],
            slot_faults: Default::default(),
            bus: BusSim::default(),
            watchdog: WatchdogStats::default(),
            op_counts: HashMap::new(),
            wd_trip: self.watchdog_trip,
            wd_ref: now,
            wd_down: false,
        };
        for (slot, cfg) in self.reactors {
            assert!(world.slot_of[slot.index()].is_none(), "two reactors in slot {slot}");
            world.add_reactor(slot, cfg, now);
        }
        SimBackend { world: Arc::new(Mutex::new(world)), clock: self.clock, injected: Default::default() }
    }
}

#[derive(Default)]
struct BusSim {
    unusable: bool,
    unusable_since: Option<chibio_clock::EpochMs>,
    unusable_since_mono: Option<MonoTime>,
    mux_resets: u64,
    transient_errors: u64,
    failed_bursts: u64,
    last_jam: Option<MonoTime>,
    last_error: Option<String>,
}

struct Reactor {
    id: DeviceId,
    led_version: LedVersion,
    params: PhysicsParams,
    state: ReactorState,
    rng: Rng,
    faults: ReactorFaults,
    /// Chip state was reset since the last `init`.
    lost_power: bool,
    /// Electrically dead: jams the bus.
    unpowered: bool,
    last_temp: HashMap<TempSensor, f64>,
}

struct World {
    clock: Arc<dyn Clock>,
    seed: u64,
    nominal_latency: bool,
    reactors: Vec<Reactor>,
    slot_of: [Option<usize>; 8],
    slot_faults: [SlotFaults; 8],
    bus: BusSim,
    watchdog: WatchdogStats,
    op_counts: HashMap<(Slot, OpKind), u64>,
    /// Watchdog power model ([`SimBuilder::watchdog_powers_reactors`]).
    wd_trip: Option<Duration>,
    /// Last pin edge (or build time).
    wd_ref: MonoTime,
    /// The watchdog has tripped: every reactor is unpowered.
    wd_down: bool,
}

/// What an operation must do before it executes.
struct Wait {
    hang: Option<(Signal, Option<Duration>)>,
    delay: Duration,
}

enum Gate {
    Go(Wait),
    Fail(BackendError),
    /// A NACK: `NoDevice`.
    Nack,
}

fn generated_id(seed: u64, slot: Slot, n: usize) -> DeviceId {
    let mut r = Rng::stream(seed, 1000 + slot.index() as u64 * 31 + n as u64);
    let s: String = (0..4).map(|_| ((r.next_u64() % 60_000) as u16 + 1000).to_string()).collect();
    DeviceId::new(s).expect("generated id is valid")
}

impl World {
    fn add_reactor(&mut self, slot: Slot, cfg: ReactorConfig, now: MonoTime) -> usize {
        let idx = self.reactors.len();
        let id = cfg.id.unwrap_or_else(|| generated_id(self.seed, slot, idx));
        let state = ReactorState::new(&cfg.physics, cfg.initial_od, cfg.initial_temp_c, now);
        self.reactors.push(Reactor {
            id,
            led_version: cfg.led_version,
            params: cfg.physics,
            state,
            rng: Rng::stream(self.seed, idx as u64),
            faults: ReactorFaults::default(),
            lost_power: false,
            unpowered: false,
            last_temp: HashMap::new(),
        });
        self.slot_of[slot.index()] = Some(idx);
        idx
    }

    /// Applies the watchdog power model up to `now`.
    fn wd_check(&mut self, now: MonoTime) {
        let Some(trip) = self.wd_trip else { return };
        if self.wd_down || now.saturating_duration_since(self.wd_ref) <= trip {
            return;
        }
        self.wd_down = true;
        let at = self.wd_ref + trip;
        for r in &mut self.reactors {
            r.state.advance(&r.params, at);
            r.state.switch_off();
            r.lost_power = true;
        }
    }

    fn jam_error(&mut self, slot: Slot, now: MonoTime, why: &str) -> BackendError {
        self.bus.mux_resets += 1;
        self.bus.transient_errors += 1;
        self.bus.failed_bursts += 1;
        self.bus.last_jam = Some(now);
        let detail = format!("slot {slot} {why}: timeout waiting for bus ready (ETIMEDOUT)");
        self.bus.last_error = Some(detail.clone());
        BackendError::BusJam { detail }
    }

    fn note_failure(&mut self, detail: &str) {
        self.bus.transient_errors += 1;
        self.bus.failed_bursts += 1;
        self.bus.last_error = Some(detail.to_string());
    }

    /// Decides the fate of one operation before it executes.
    fn gate(&mut self, slot: Slot, op: OpKind, extra: Duration) -> Gate {
        *self.op_counts.entry((slot, op)).or_default() += 1;
        let now = self.clock.now();
        if self.bus.unusable {
            let detail = "multiplexer cannot be switched or verified".to_string();
            self.note_failure(&detail);
            return Gate::Fail(BackendError::Mux { detail });
        }
        self.wd_check(now);
        let ridx = self.slot_of[slot.index()];
        let unpowered = ridx.is_some_and(|i| self.reactors[i].unpowered || self.wd_down);
        if self.slot_faults[slot.index()].bus_jam {
            return Gate::Fail(self.jam_error(slot, now, "holds SDA/SCL low"));
        }
        if unpowered {
            return Gate::Fail(self.jam_error(slot, now, "is unpowered"));
        }
        let f = &mut self.slot_faults[slot.index()];
        if let Some(spec) = &mut f.fail {
            if spec.only.is_none_or(|o| o == op) {
                let kind = spec.kind;
                spec.count -= 1;
                if spec.count == 0 {
                    f.fail = None;
                }
                let detail = format!("injected {kind:?} on slot {slot} ({op:?})");
                self.note_failure(&detail);
                return match kind {
                    FailKind::Nack => Gate::Nack,
                    k => Gate::Fail(k.error(detail)),
                };
            }
        }
        let mut wait = Wait { hang: None, delay: Duration::ZERO };
        if let Some(h) = &mut f.hang {
            let hangs = h.remaining.is_none_or(|n| n > 0);
            if hangs {
                if let Some(n) = &mut h.remaining {
                    *n -= 1;
                }
                wait.hang = Some((h.signal.clone(), h.timeout));
            }
            if h.remaining == Some(0) {
                f.hang = None;
            }
        }
        if let Some((d, n)) = &mut f.slow {
            wait.delay += *d;
            if let Some(n) = n {
                *n -= 1;
                if *n == 0 {
                    f.slow = None;
                }
            }
        }
        if self.nominal_latency {
            wait.delay += op.nominal_duration() + extra;
        }
        Gate::Go(wait)
    }
}

/// The simulated backend. Cheap to clone: all clones share one world, so a
/// test keeps a handle for fault injection and inspection while the HAL core
/// owns another.
#[derive(Clone)]
pub struct SimBackend {
    world: Arc<Mutex<World>>,
    clock: Arc<dyn Clock>,
    /// Faults installed through `Backend::fault_inject` (see `inject.rs`).
    pub(crate) injected: Arc<Mutex<crate::inject::Registry>>,
}

impl std::fmt::Debug for SimBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimBackend").finish_non_exhaustive()
    }
}

impl SimBackend {
    fn w(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The clock the physics runs on.
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// Runs `f` on the reactor in `slot`, after bringing its physics up to
    /// date. `None` if the slot is empty.
    fn with_reactor<T>(&self, slot: Slot, f: impl FnOnce(&mut Reactor) -> T) -> Option<T> {
        let mut w = self.w();
        let now = w.clock.now();
        w.wd_check(now);
        let i = w.slot_of[slot.index()]?;
        let r = &mut w.reactors[i];
        r.state.advance(&r.params, now);
        Some(f(r))
    }

    // ---------------------------------------------------------------
    // Topology
    // ---------------------------------------------------------------

    /// Plugs a new reactor into an empty `slot`.
    ///
    /// # Panics
    /// If the slot is occupied.
    pub fn plug(&self, slot: Slot, cfg: ReactorConfig) -> ReactorKey {
        let mut w = self.w();
        assert!(w.slot_of[slot.index()].is_none(), "slot {slot} is occupied");
        let now = w.clock.now();
        ReactorKey(w.add_reactor(slot, cfg, now))
    }

    /// Unplugs the reactor in `slot` (the slot then probes as empty). The
    /// reactor keeps simulating; [`plug_existing`](SimBackend::plug_existing)
    /// puts it back (anywhere).
    pub fn unplug(&self, slot: Slot) -> Option<ReactorKey> {
        let mut w = self.w();
        w.slot_of[slot.index()].take().map(ReactorKey)
    }

    /// Plugs an unplugged reactor into an empty slot.
    ///
    /// # Panics
    /// If the slot is occupied or the reactor is plugged in already.
    pub fn plug_existing(&self, key: ReactorKey, slot: Slot) {
        let mut w = self.w();
        assert!(w.slot_of[slot.index()].is_none(), "slot {slot} is occupied");
        assert!(!w.slot_of.contains(&Some(key.0)), "reactor {key:?} is plugged in already");
        w.slot_of[slot.index()] = Some(key.0);
    }

    /// Moves the reactor in `from` to the empty slot `to`.
    ///
    /// # Panics
    /// If `from` is empty or `to` is occupied.
    pub fn move_reactor(&self, from: Slot, to: Slot) {
        let k = self.unplug(from).unwrap_or_else(|| panic!("slot {from} is empty"));
        self.plug_existing(k, to);
    }

    /// The reactor currently in `slot`.
    pub fn reactor_in(&self, slot: Slot) -> Option<ReactorKey> {
        self.w().slot_of[slot.index()].map(ReactorKey)
    }

    /// The slot `key` is plugged into.
    pub fn slot_of(&self, key: ReactorKey) -> Option<Slot> {
        self.w().slot_of.iter().position(|s| *s == Some(key.0)).and_then(Slot::from_index)
    }

    /// Changes the ID the reactor in `slot` reports (to make duplicates).
    pub fn set_device_id(&self, slot: Slot, id: DeviceId) {
        let mut w = self.w();
        if let Some(i) = w.slot_of[slot.index()] {
            w.reactors[i].id = id;
        }
    }

    // ---------------------------------------------------------------
    // Ground truth and inspection
    // ---------------------------------------------------------------

    /// Ground truth of the reactor in `slot` at the current clock time.
    pub fn snapshot(&self, slot: Slot) -> Option<ReactorSnapshot> {
        let key = self.reactor_in(slot)?;
        let wd_down = {
            let mut w = self.w();
            let now = w.clock.now();
            w.wd_check(now);
            w.wd_down
        };
        self.with_reactor(slot, |r| ReactorSnapshot {
            key,
            id: r.id.clone(),
            led_version: r.led_version,
            od: r.state.od,
            volume_ml: r.state.volume_ml,
            temp_c: r.state.temp_c,
            board_c: r.state.board_c,
            ext_c: r.state.ext_c,
            ambient_c: r.state.ambient_c,
            powered: !r.unpowered && !wd_down,
            pumps: r.state.pumps,
        })
    }

    /// Sets the true culture density.
    pub fn set_od(&self, slot: Slot, od: f64) {
        self.with_reactor(slot, |r| r.state.od = od);
    }

    /// Sets the true vial temperature (the board/external sensors follow).
    pub fn set_temp(&self, slot: Slot, temp_c: f64) {
        self.with_reactor(slot, |r| r.state.temp_c = temp_c);
    }

    /// Sets the ambient temperature of this reactor.
    pub fn set_ambient(&self, slot: Slot, ambient_c: f64) {
        self.with_reactor(slot, |r| r.state.ambient_c = ambient_c);
    }

    /// The register value of an output (`OFF` count or DAC code).
    pub fn output_raw(&self, slot: Slot, output: Output) -> Option<u16> {
        self.with_reactor(slot, |r| r.state.raw[output_index(output)])
    }

    /// The effective level of an output (after register quantisation).
    pub fn output_level(&self, slot: Slot, output: Output) -> Option<f64> {
        self.with_reactor(slot, |r| r.state.level(output))
    }

    /// The H-bridge state of a pump.
    pub fn pump_drive(&self, slot: Slot, pump: PumpId) -> Option<PumpDrive> {
        self.with_reactor(slot, |r| r.state.pumps[pump_index(pump)])
    }

    /// How many times `op` was called on `slot` (including failed calls).
    pub fn op_count(&self, slot: Slot, op: OpKind) -> u64 {
        self.w().op_counts.get(&(slot, op)).copied().unwrap_or(0)
    }

    /// Watchdog pin statistics.
    pub fn watchdog_stats(&self) -> WatchdogStats {
        self.w().watchdog
    }

    // ---------------------------------------------------------------
    // Fault injection: slot / bus level
    // ---------------------------------------------------------------

    /// Fails the next `count` operations on `slot` with `kind`; with
    /// `only`, just that kind of operation (others pass and don't count).
    pub fn fail_next(&self, slot: Slot, count: u32, kind: FailKind, only: Option<OpKind>) {
        self.w().slot_faults[slot.index()].fail = (count > 0).then_some(FailSpec { count, kind, only });
    }

    /// Makes `slot` jam the bus (or stops doing so): while set, every
    /// operation on the slot fails with [`BackendError::BusJam`] and the bus
    /// health counts a mux reset.
    pub fn set_bus_jam(&self, slot: Slot, on: bool) {
        self.w().slot_faults[slot.index()].bus_jam = on;
    }

    /// Makes every operation on `slot` take `delay` extra (on the clock), for
    /// the next `ops` operations (`None` = until cleared with a zero delay).
    pub fn set_slow(&self, slot: Slot, delay: Duration, ops: Option<u32>) {
        self.w().slot_faults[slot.index()].slow = (!delay.is_zero()).then_some((delay, ops));
    }

    /// Hangs operations on `slot` per `spec`. Hung operations wait on the
    /// clock until [`release_hangs`](SimBackend::release_hangs) or the
    /// timeout (then they fail with `Timeout`).
    pub fn hang(&self, slot: Slot, spec: HangSpec) {
        self.w().slot_faults[slot.index()].hang =
            Some(ActiveHang { remaining: spec.ops, timeout: spec.timeout, signal: Signal::new() });
    }

    /// Ends a [`hang`](SimBackend::hang): waiting operations proceed and
    /// later ones are not hung.
    pub fn release_hangs(&self, slot: Slot) {
        let h = self.w().slot_faults[slot.index()].hang.take();
        if let Some(h) = h {
            h.signal.raise();
        }
    }

    /// Makes the bus unusable independent of any slot (every operation fails
    /// with `Mux`, `recover_bus` fails), or usable again.
    pub fn set_bus_unusable(&self, on: bool) {
        let mut w = self.w();
        if on && !w.bus.unusable {
            w.bus.unusable_since = Some(w.clock.wall());
            w.bus.unusable_since_mono = Some(w.clock.now());
        } else if !on {
            w.bus.unusable_since = None;
            w.bus.unusable_since_mono = None;
        }
        w.bus.unusable = on;
    }

    // ---------------------------------------------------------------
    // Fault injection: reactor level
    // ---------------------------------------------------------------

    /// Power-cycles the reactor in `slot` for an instant: all chip state is
    /// reset (outputs 0, pumps off) and [`SlotBackend::power_lost`] reports
    /// `true` until the next `init`.
    pub fn power_cycle(&self, slot: Slot) {
        self.with_reactor(slot, |r| {
            r.state.switch_off();
            r.lost_power = true;
        });
    }

    /// Cuts (`false`) or restores (`true`) the reactor's power. An unpowered
    /// reactor stops everything and jams the bus (verified on the device);
    /// restoring power resets the chips like a power cycle.
    pub fn set_powered(&self, slot: Slot, powered: bool) {
        self.with_reactor(slot, |r| {
            if !powered {
                r.state.switch_off();
            } else if r.unpowered {
                r.lost_power = true;
            }
            r.unpowered = !powered;
        });
    }

    /// Makes a thermometer misbehave (`None` = healthy again).
    pub fn set_sensor_fault(&self, slot: Slot, sensor: TempSensor, fault: Option<SensorFault>) {
        let mut w = self.w();
        if let Some(i) = w.slot_of[slot.index()] {
            match fault {
                Some(f) => w.reactors[i].faults.sensors.insert(sensor, f),
                None => w.reactors[i].faults.sensors.remove(&sensor),
            };
        }
    }

    /// Makes the spectrometer misbehave (`None` = healthy again).
    pub fn set_spectrum_fault(&self, slot: Slot, fault: Option<SpectrumFault>) {
        let mut w = self.w();
        if let Some(i) = w.slot_of[slot.index()] {
            w.reactors[i].faults.spectrum = fault;
        }
    }

    /// Makes `read_device_id` fail (probe still works): an unidentified slot.
    pub fn set_id_unreadable(&self, slot: Slot, on: bool) {
        let mut w = self.w();
        if let Some(i) = w.slot_of[slot.index()] {
            w.reactors[i].faults.id_unreadable = on;
        }
    }

    /// Makes LED-version detection ambiguous: `init` reports `V1` with
    /// `led_version_guessed = true`.
    pub fn set_led_detection_ambiguous(&self, slot: Slot, on: bool) {
        let mut w = self.w();
        if let Some(i) = w.slot_of[slot.index()] {
            w.reactors[i].faults.led_ambiguous = on;
        }
    }
}

impl Backend for SimBackend {
    type Slot = SimSlot;

    fn kind(&self) -> BackendKind {
        BackendKind::Sim
    }

    fn slots(&self) -> Vec<Slot> {
        Slot::ALL.to_vec()
    }

    fn open_slot(&self, slot: Slot) -> Result<SimSlot, BackendError> {
        Ok(SimSlot { slot, backend: self.clone() })
    }

    fn sim_set_od(&self, slot: Slot, od: f64) -> Result<(), BackendError> {
        if !od.is_finite() || !(0.0..=10.0).contains(&od) {
            return Err(BackendError::InvalidArgument { detail: format!("OD {od} out of range 0..=10") });
        }
        self.with_reactor(slot, |r| r.state.od = od).ok_or_else(|| BackendError::NoDevice { detail: format!("no simulated reactor in slot {slot}") })
    }

    fn fault_inject(&self, spec: chibio_api::fault::FaultSpec) -> Result<chibio_api::fault::FaultId, BackendError> {
        self.inject_stub(spec)
    }

    fn fault_clear(&self, id: Option<chibio_api::fault::FaultId>) -> Result<u32, BackendError> {
        self.clear_stub(id)
    }

    fn fault_list(&self) -> Result<Vec<chibio_api::fault::ActiveFault>, BackendError> {
        self.list_stub()
    }

    fn sim_snapshot(&self, slot: Slot) -> Result<chibio_api::fault::SimSnapshot, BackendError> {
        self.snapshot_stub(slot)
    }

    fn set_watchdog_pin(&self, high: bool) -> Result<(), BackendError> {
        let mut w = self.w();
        let now = w.clock.now();
        w.wd_check(now);
        if w.watchdog.level != high {
            w.wd_ref = now;
            if w.wd_down {
                w.wd_down = false;
                for r in &mut w.reactors {
                    r.state.advance(&r.params, now);
                    r.lost_power = true;
                }
            }
        }
        let wd = &mut w.watchdog;
        wd.calls += 1;
        if wd.level != high {
            if high {
                wd.rising_edges += 1;
            } else {
                wd.falling_edges += 1;
            }
            wd.level = high;
            wd.last_edge = Some(now);
        }
        Ok(())
    }

    fn bus_health(&self) -> BusHealth {
        let w = self.w();
        let now = w.clock.now();
        let b = &w.bus;
        let state = if b.unusable {
            let since = b.unusable_since_mono.unwrap_or(now);
            if now.saturating_duration_since(since) > BUS_FAULT_AFTER { BusState::Fault } else { BusState::Degraded }
        } else if b.last_jam.is_some_and(|j| now.saturating_duration_since(j) < JAM_DEGRADED_FOR) {
            BusState::Degraded
        } else {
            BusState::Ok
        };
        BusHealth {
            state,
            mux_resets: b.mux_resets,
            transient_errors: b.transient_errors,
            failed_bursts: b.failed_bursts,
            unusable_since: b.unusable_since,
            last_error: b.last_error.clone(),
        }
    }

    fn recover_bus(&self) -> Result<(), BackendError> {
        let mut w = self.w();
        w.bus.mux_resets += 1;
        if w.bus.unusable {
            let detail = "bus still jammed with no channel selected".to_string();
            w.bus.last_error = Some(detail.clone());
            return Err(BackendError::Mux { detail });
        }
        Ok(())
    }
}

/// The per-slot handle of a [`SimBackend`].
pub struct SimSlot {
    slot: Slot,
    backend: SimBackend,
}

impl SimSlot {
    /// Runs one operation: gate (faults), waits (hang/slow/latency) without
    /// the world lock, then `f` on the reactor with its physics up to date.
    /// An empty slot answers via `empty`.
    fn exec<T>(
        &mut self,
        op: OpKind,
        extra: Duration,
        empty: impl FnOnce() -> Result<T, BackendError>,
        f: impl FnOnce(&mut Reactor) -> Result<T, BackendError>,
    ) -> Result<T, BackendError> {
        let slot = self.slot;
        let gate = self.backend.w().gate(slot, op, extra);
        let wait = match gate {
            Gate::Go(w) => w,
            Gate::Fail(e) => return Err(e),
            // A probe maps `NoDevice` to `Ok(false)`.
            Gate::Nack => return Err(BackendError::NoDevice { detail: format!("NACK on slot {slot}") }),
        };
        let clock = self.backend.clock.clone();
        if let Some((signal, timeout)) = wait.hang {
            let deadline = timeout.map(|t| clock.now() + t);
            if clock.wait_until(deadline, Some(&signal)) == WaitOutcome::DeadlineReached {
                let detail = format!("operation on slot {slot} hung (ETIMEDOUT)");
                self.backend.w().note_failure(&detail);
                return Err(BackendError::Timeout { detail });
            }
        }
        if !wait.delay.is_zero() {
            clock.sleep(wait.delay);
        }
        let mut w = self.backend.w();
        let now = w.clock.now();
        let Some(i) = w.slot_of[slot.index()] else {
            drop(w);
            return empty();
        };
        let r = &mut w.reactors[i];
        r.state.advance(&r.params, now);
        f(r)
    }

    fn empty_err(&self) -> BackendError {
        BackendError::NoDevice { detail: format!("no device answered on slot {}", self.slot) }
    }
}

fn quantise(x: f64, step: f64) -> f64 {
    (x / step).round() * step
}

impl SlotBackend for SimSlot {
    fn slot(&self) -> Slot {
        self.slot
    }

    fn probe(&mut self) -> Result<bool, BackendError> {
        // A clean NACK (empty slot or injected) is `Ok(false)`.
        match self.exec(OpKind::Probe, Duration::ZERO, || Ok(false), |_| Ok(true)) {
            Err(BackendError::NoDevice { .. }) => Ok(false),
            other => other,
        }
    }

    fn read_device_id(&mut self) -> Result<DeviceId, BackendError> {
        let slot = self.slot;
        let empty = self.empty_err();
        self.exec(
            OpKind::ReadId,
            Duration::ZERO,
            move || Err(empty),
            move |r| {
                if r.faults.id_unreadable {
                    Err(BackendError::Bus { detail: format!("slot {slot}: cannot read ID words 0x3C-0x3F") })
                } else {
                    Ok(r.id.clone())
                }
            },
        )
    }

    fn init(&mut self) -> Result<SlotInit, BackendError> {
        let empty = self.empty_err();
        self.exec(
            OpKind::Init,
            Duration::ZERO,
            move || Err(empty),
            |r| {
                r.state.switch_off();
                r.lost_power = false;
                Ok(if r.faults.led_ambiguous {
                    SlotInit { led_version: LedVersion::V1, led_version_guessed: true }
                } else {
                    SlotInit { led_version: r.led_version, led_version_guessed: false }
                })
            },
        )
    }

    fn power_lost(&mut self) -> Result<bool, BackendError> {
        let empty = self.empty_err();
        self.exec(OpKind::PowerLost, Duration::ZERO, move || Err(empty), |r| Ok(r.lost_power))
    }

    fn set_output(&mut self, output: Output, level: f64) -> Result<(), BackendError> {
        if !(0.0..=1.0).contains(&level) {
            return Err(BackendError::InvalidArgument { detail: format!("level {level} outside [0, 1]") });
        }
        let empty = self.empty_err();
        self.exec(OpKind::SetOutput, Duration::ZERO, move || Err(empty), move |r| {
            r.state.set_level(output, level);
            Ok(())
        })
    }

    fn set_pump(&mut self, pump: PumpId, drive: PumpDrive) -> Result<(), BackendError> {
        let empty = self.empty_err();
        self.exec(OpKind::SetPump, Duration::ZERO, move || Err(empty), move |r| {
            r.state.pumps[pump_index(pump)] = drive;
            Ok(())
        })
    }

    fn read_temperature(&mut self, sensor: TempSensor) -> Result<f64, BackendError> {
        let slot = self.slot;
        let empty = self.empty_err();
        self.exec(OpKind::ReadTemperature, Duration::ZERO, move || Err(empty), move |r| {
            let (truth, noise, step) = match sensor {
                TempSensor::Ir => (r.state.temp_c, r.params.ir_noise_c, 0.02),
                TempSensor::Internal => (r.state.board_c, r.params.mcp_noise_c, 1.0 / 16.0),
                TempSensor::External => (r.state.ext_c, r.params.mcp_noise_c, 1.0 / 16.0),
            };
            let value = match r.faults.sensors.get(&sensor).copied() {
                None => quantise(truth + r.rng.noise(noise), step),
                Some(SensorFault::Stuck) => *r.last_temp.entry(sensor).or_insert_with(|| quantise(truth, step)),
                Some(SensorFault::Fixed(v)) => v,
                Some(SensorFault::Garbage { min, max }) => r.rng.range(min, max),
                Some(SensorFault::Fail(k)) => {
                    return Err(k.error(format!("slot {slot}: {sensor:?} thermometer read failed")));
                }
            };
            r.last_temp.insert(sensor, value);
            Ok(value)
        })
    }

    fn read_spectrum(&mut self, shot: &SpectrumShot) -> Result<ShotResult, BackendError> {
        let n = shot.bands.len();
        let distinct = shot.bands.iter().collect::<std::collections::HashSet<&Band>>().len();
        if n == 0 || n > 6 || distinct != n || shot.gain > 10 {
            return Err(BackendError::InvalidArgument { detail: format!("bad spectrum shot {shot:?}") });
        }
        let slot = self.slot;
        let empty = self.empty_err();
        let integration = Duration::from_secs_f64((shot.steps as f64 + 1.0) * 0.00278 + 0.2);
        let shot = shot.clone();
        self.exec(OpKind::ReadSpectrum, integration, move || Err(empty), move |r| {
            match r.faults.spectrum {
                Some(SpectrumFault::Fail(k)) => {
                    return Err(k.error(format!("slot {slot}: spectrometer read failed")));
                }
                Some(SpectrumFault::Stuck(v)) => {
                    return Ok(ShotResult { counts: vec![v; n], saturated: v == u16::MAX });
                }
                Some(SpectrumFault::Saturated) => {
                    return Ok(ShotResult { counts: vec![u16::MAX; n], saturated: true });
                }
                Some(SpectrumFault::Garbage) => {
                    let counts: Vec<u16> = (0..n).map(|_| (r.rng.next_u64() & 0xFFFF) as u16).collect();
                    let saturated = counts.contains(&u16::MAX);
                    return Ok(ShotResult { counts, saturated });
                }
                None => {}
            }
            let expected = r.state.expected_counts(&r.params, r.led_version, &shot);
            let (counts, saturated) = ReactorState::noisy_counts(&r.params, &mut r.rng, &expected);
            Ok(ShotResult { counts, saturated })
        })
    }

    /// One attempt; fails with `BusJam` on a jammed slot (the reactor cannot
    /// be reached), like the real hardware.
    fn emergency_off(&mut self) -> Result<(), BackendError> {
        let empty = self.empty_err();
        self.exec(OpKind::EmergencyOff, Duration::ZERO, move || Err(empty), |r| {
            for o in Output::ALL {
                if !matches!(o, Output::Laser650) {
                    r.state.set_level(o, 0.0);
                }
            }
            Ok(())
        })
    }

    fn all_off(&mut self) -> Result<(), BackendError> {
        let empty = self.empty_err();
        self.exec(OpKind::AllOff, Duration::ZERO, move || Err(empty), |r| {
            r.state.switch_off();
            Ok(())
        })
    }
}
