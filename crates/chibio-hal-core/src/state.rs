//! The core's bookkeeping: devices, routing, slots, leases, outputs.
//!
//! All of it lives in one `Mutex<State>` that is held only for short,
//! non-blocking critical sections (never across a backend call or a wait).
//!
//! **Desired vs. hardware state.** `Device::outputs`/`pumps` hold the
//! *desired* state. Hardware writes happen only on the slot's executor.
//! Safety transitions (lease expiry/release, TTL expiry, pump stop, interlock
//! trip, spin-up steps) change the desired state immediately, under the lock,
//! and add the resource to `Device::dirty`; a front-of-queue safety pass on
//! the executor then writes the desired values. A `set_outputs` job that
//! raced with such a transition re-checks its lease before recording, so the
//! safe value always wins.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use chibio_api::backend::PumpDrive;
use chibio_api::hal::{
    FaultReason, HalError, LeaseInfo, LedVersion, OutputState, PumpRun, ReactorInfo, ReactorState,
    SlotContent, SlotStatus,
};
use chibio_api::{DeviceId, Direction, LeaseId, Output, PumpId, Resource, Slot};
use chibio_clock::{EpochMs, MonoTime};

use crate::interlock::Interlock;

#[derive(Clone, Debug)]
pub(crate) struct Spinup {
    pub steps: Vec<(f64, Duration)>,
    pub idx: usize,
    /// When the current step ends (meaningless while `awaiting_write`).
    pub step_until: MonoTime,
    /// The step `idx` is due to be written but its write has not returned
    /// yet; its hold is timed from that write, and no step is ever skipped.
    pub awaiting_write: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct OutState {
    /// Desired level (for STIR during spin-up: the target). Always > 0
    /// (zero outputs are not stored).
    pub level: f64,
    pub ttl: Option<MonoTime>,
    pub spinup: Option<Spinup>,
}

impl OutState {
    /// The level the hardware should have right now.
    pub fn effective(&self) -> f64 {
        match &self.spinup {
            Some(s) => s.steps.get(s.idx).map(|x| x.0).unwrap_or(self.level),
            None => self.level,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PumpState {
    pub dir: Direction,
    pub until: MonoTime,
}

pub(crate) fn drive(d: Direction) -> PumpDrive {
    match d {
        Direction::Forward => PumpDrive::Forward,
        Direction::Reverse => PumpDrive::Reverse,
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Lease {
    pub holder: String,
    pub resources: Vec<Resource>,
    pub expires: MonoTime,
}

#[derive(Debug)]
pub(crate) struct Device {
    pub id: DeviceId,
    pub slot: Option<Slot>,
    pub state: ReactorState,
    pub led_version: Option<LedVersion>,
    pub boot_epoch: u64,
    pub leases: BTreeMap<LeaseId, Lease>,
    pub outputs: BTreeMap<Output, OutState>,
    pub pumps: BTreeMap<PumpId, PumpState>,
    /// Resources whose hardware value must be (re)written by a safety pass.
    pub dirty: BTreeSet<Resource>,
    /// A safety pass is queued and has not started yet.
    pub pass_pending: bool,
    /// An init job is queued for this device (set by scans/renew).
    pub init_pending: bool,
    pub interlock: Interlock,
    pub consecutive_failures: u32,
    pub last_ok: Option<EpochMs>,
}

impl Device {
    pub fn new(id: DeviceId) -> Self {
        Device {
            id,
            slot: None,
            state: ReactorState::Absent,
            led_version: None,
            boot_epoch: 0,
            leases: BTreeMap::new(),
            outputs: BTreeMap::new(),
            pumps: BTreeMap::new(),
            dirty: BTreeSet::new(),
            pass_pending: false,
            init_pending: false,
            interlock: Interlock::default(),
            consecutive_failures: 0,
            last_ok: None,
        }
    }

    pub fn is_ready(&self) -> bool {
        self.state == ReactorState::Ready
    }

    /// The error for an operation on a device that is not Ready.
    pub fn not_ready_error(&self) -> Option<HalError> {
        match &self.state {
            ReactorState::Ready => None,
            ReactorState::Absent => Some(HalError::Absent {
                device_id: self.id.clone(),
            }),
            ReactorState::Faulted { reason } => Some(HalError::Faulted {
                device_id: self.id.clone(),
                reason: reason.clone(),
            }),
        }
    }

    pub fn heating(&self) -> bool {
        self.outputs.contains_key(&Output::Heat)
    }

    /// Whether a hazardous output (HEAT, UV or a pump) may be on in the
    /// hardware, and if so how long it would have stayed on anyway: the
    /// remaining TTL or pump run (capped by `cfg`); zero for a pending
    /// safe-off write. Used whenever the bookkeeping is about to be dropped
    /// without a confirmed off (docs/SAFETY.md §6.7).
    pub fn hazard(&self, now: MonoTime, cfg: &chibio_api::safety::SafetyConfig) -> Option<Duration> {
        hazard_of(&self.outputs, &self.pumps, &self.dirty, now, cfg)
    }
}

/// Output bookkeeping dropped by [`Device::reset_outputs`] or
/// [`Device::fault`]. The invariant (docs/SAFETY.md §6.7): bookkeeping of a
/// hazardous output (HEAT, UV, pump) is only dropped together with a
/// confirmed off — an init or all-off that succeeded, or the power loss of a
/// pause or power cycle — otherwise the slot becomes `unconfirmed_off` and a
/// controlled power cycle is scheduled.
#[must_use = "dropped output bookkeeping: confirm an off or escalate (docs/SAFETY.md §6.7)"]
pub(crate) struct Dropped {
    outputs: BTreeMap<Output, OutState>,
    pumps: BTreeMap<PumpId, PumpState>,
    dirty: BTreeSet<Resource>,
}

impl Dropped {
    /// See [`Device::hazard`].
    pub fn hazard(&self, now: MonoTime, cfg: &chibio_api::safety::SafetyConfig) -> Option<Duration> {
        hazard_of(&self.outputs, &self.pumps, &self.dirty, now, cfg)
    }

    /// The outputs are known to be off, or another path is responsible for
    /// them (the caller says which in a comment).
    pub fn handled(self) {}
}

fn hazard_of(
    outputs: &BTreeMap<Output, OutState>,
    pumps: &BTreeMap<PumpId, PumpState>,
    dirty: &BTreeSet<Resource>,
    now: MonoTime,
    cfg: &chibio_api::safety::SafetyConfig,
) -> Option<Duration> {
    {
        let mut grace: Option<Duration> = None;
        let mut add = |left: Duration| grace = Some(grace.map_or(left, |g: Duration| g.max(left)));
        for (o, cap) in [(Output::Heat, cfg.max_heat_ttl), (Output::Uv, cfg.max_uv_ttl)] {
            match outputs.get(&o) {
                Some(s) => add(s.ttl.map(|t| t - now).unwrap_or(cap).min(cap)),
                None if dirty.contains(&Resource::Output(o)) => add(Duration::ZERO),
                None => {}
            }
        }
        for p in pumps.values() {
            add((p.until - now).min(cfg.max_pump_run));
        }
        if dirty.iter().any(|r| matches!(r, Resource::Pump(_))) {
            add(Duration::ZERO);
        }
        grace
    }
}

impl Device {

    /// Sets a resource's desired value to safe (0 / off) and marks it dirty.
    pub fn safe_resource(&mut self, r: Resource) {
        match r {
            Resource::Output(o) => {
                if o == Output::Heat {
                    self.interlock.heat_on_since = None;
                }
                self.outputs.remove(&o);
            }
            Resource::Pump(p) => {
                self.pumps.remove(&p);
            }
        }
        self.dirty.insert(r);
    }

    /// Removes a lease and safes its resources. Returns whether it existed.
    pub fn drop_lease(&mut self, id: LeaseId) -> bool {
        match self.leases.remove(&id) {
            Some(l) => {
                for r in l.resources {
                    self.safe_resource(r);
                }
                true
            }
            None => false,
        }
    }

    /// The live lease `id` (not expired at `now`), else `LeaseExpired`.
    pub fn live_lease(&self, id: LeaseId, now: MonoTime) -> Result<&Lease, HalError> {
        match self.leases.get(&id) {
            Some(l) if l.expires > now => Ok(l),
            _ => Err(HalError::LeaseExpired { lease: id }),
        }
    }

    /// Forgets all output/pump state: the chips were (re)initialised or are
    /// unreachable. Leases are kept. The caller must deal with what was
    /// dropped (see [`Dropped`]).
    pub fn reset_outputs(&mut self) -> Dropped {
        self.interlock.heat_on_since = None;
        Dropped {
            outputs: std::mem::take(&mut self.outputs),
            pumps: std::mem::take(&mut self.pumps),
            dirty: std::mem::take(&mut self.dirty),
        }
    }

    /// Enters `Faulted`: drops leases and output state. The caller confirms
    /// an off or escalates (see [`Dropped`]; a bus jam has its own path).
    pub fn fault(&mut self, reason: FaultReason) -> Dropped {
        tracing::warn!(device = %self.id, slot = ?self.slot, %reason, "reactor faulted");
        self.state = ReactorState::Faulted { reason };
        self.leases.clear();
        self.pass_pending = false;
        self.reset_outputs()
    }

    pub fn info(&self, now: MonoTime) -> ReactorInfo {
        ReactorInfo {
            device_id: self.id.clone(),
            slot: self.slot,
            state: self.state.clone(),
            led_version: self.led_version,
            boot_epoch: self.boot_epoch,
            leases: self
                .leases
                .iter()
                .filter(|(_, l)| l.expires > now)
                .map(|(id, l)| LeaseInfo {
                    id: *id,
                    holder: l.holder.clone(),
                    resources: l.resources.clone(),
                    expires_in: l.expires - now,
                })
                .collect(),
            outputs: self
                .outputs
                .iter()
                .map(|(o, s)| OutputState {
                    output: *o,
                    level: s.level,
                    ttl_remaining: s.ttl.map(|t| t - now),
                    spinning_up: s.spinup.is_some(),
                })
                .collect(),
            pumps: self
                .pumps
                .iter()
                .map(|(p, s)| PumpRun {
                    pump: *p,
                    direction: s.dir,
                    remaining: s.until - now,
                })
                .collect(),
            heater_lock: self.interlock.info(),
            consecutive_failures: self.consecutive_failures,
            last_ok: self.last_ok,
        }
    }
}

/// What the core believes is in a slot.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SlotKind {
    Empty,
    Device(DeviceId),
    Unidentified(String),
    Duplicate(DeviceId),
    /// Quarantined (bus jam). Never selected except by the backed-off
    /// re-probe, an explicit re-probe request, and the single emergency-off
    /// burst right after a jam with HEAT/UV possibly on.
    Jammed {
        device: Option<DeviceId>,
        next_probe: MonoTime,
        attempts: u32,
        /// HEAT or UV may still be on in this (unreachable) reactor: the
        /// emergency off failed; a controlled power cycle is scheduled.
        hot: bool,
        /// No automatic re-probes (too many power cycles); only an explicit
        /// re-probe / `reset_fault` re-admits it.
        manual_only: bool,
    },
}

impl SlotKind {
    pub fn device(&self) -> Option<&DeviceId> {
        match self {
            SlotKind::Device(d) | SlotKind::Duplicate(d) => Some(d),
            SlotKind::Jammed { device, .. } => device.as_ref(),
            _ => None,
        }
    }

    pub fn status(&self, slot: Slot, now: MonoTime) -> SlotStatus {
        let content = match self {
            SlotKind::Empty => SlotContent::Empty,
            SlotKind::Device(d) => SlotContent::Device {
                device_id: d.clone(),
            },
            SlotKind::Unidentified(detail) => SlotContent::Unidentified {
                detail: detail.clone(),
            },
            SlotKind::Duplicate(d) => SlotContent::Duplicate {
                device_id: d.clone(),
            },
            SlotKind::Jammed {
                device,
                next_probe,
                manual_only,
                ..
            } => {
                let left = *next_probe - now;
                SlotContent::Jammed {
                    device_id: device.clone(),
                    retry_in_s: if *manual_only {
                        u64::MAX
                    } else {
                        left.as_secs() + u64::from(left.subsec_nanos() > 0)
                    },
                }
            }
        };
        SlotStatus { slot, content }
    }
}

pub(crate) struct State {
    pub devices: BTreeMap<DeviceId, Device>,
    pub slots: BTreeMap<Slot, SlotKind>,
    pub next_lease: u64,
    /// The running scan, joined by concurrent `scan` calls.
    pub scan: Option<
        std::sync::Arc<
            crate::oneshot::OneShot<chibio_api::hal::HalResult<chibio_api::hal::ScanResult>>,
        >,
    >,
    /// The core's own view of bus usability: set on the first `Mux` error,
    /// cleared by any successful slot operation or `recover_bus`.
    pub bus_unusable_since: Option<MonoTime>,
    /// The watchdog stopped toggling (bus fault, stuck executor): every
    /// reactor lost power; once healthy again all are re-initialised.
    pub watchdog_stopped: bool,
    /// No bus traffic except the re-initialisation scan: the reactors are
    /// (or are about to be) unpowered because the watchdog stopped. Device
    /// operations fail with `Unavailable` meanwhile.
    pub paused: bool,
    /// A controlled power cycle is due at this time (docs/SAFETY.md §6.5).
    pub powercycle_at: Option<MonoTime>,
    /// A controlled power cycle is running: the watchdog is held off until
    /// this time.
    pub powercycle_until: Option<MonoTime>,
    /// Controlled power cycles done for each device (for rate limiting).
    pub powercycle_history: BTreeMap<DeviceId, Vec<MonoTime>>,
    /// Slots where HEAT, UV or a pump may be on although the core no longer
    /// tracks them (the bookkeeping was dropped without a confirmed off).
    /// A successful all-off or init of the slot removes it; otherwise the
    /// next controlled power cycle covers it (docs/SAFETY.md §6.7).
    pub unconfirmed_off: BTreeSet<Slot>,
    pub shutting_down: bool,
}

/// What [`State::jam_slot`] found.
pub(crate) struct JamInfo {
    /// HEAT or UV may be on in the jammed reactor.
    pub hot: bool,
    /// How long the hot output(s) would have stayed on anyway: the remaining
    /// TTL (capped); zero if the hardware state is unknown or the TTL has
    /// already run out (a pending safe-off write). `None` if the slot was
    /// already known to be hot (keep the existing schedule).
    pub grace: Option<Duration>,
}

impl State {
    pub fn new(slots: &[Slot], lease_seed: u64) -> Self {
        State {
            devices: BTreeMap::new(),
            slots: slots.iter().map(|s| (*s, SlotKind::Empty)).collect(),
            next_lease: lease_seed,
            scan: None,
            bus_unusable_since: None,
            watchdog_stopped: false,
            paused: false,
            powercycle_at: None,
            powercycle_until: None,
            powercycle_history: BTreeMap::new(),
            unconfirmed_off: BTreeSet::new(),
            shutting_down: false,
        }
    }

    pub fn device(&self, id: &DeviceId) -> Result<&Device, HalError> {
        self.devices.get(id).ok_or_else(|| HalError::Absent {
            device_id: id.clone(),
        })
    }

    pub fn device_mut(&mut self, id: &DeviceId) -> Result<&mut Device, HalError> {
        self.devices.get_mut(id).ok_or_else(|| HalError::Absent {
            device_id: id.clone(),
        })
    }

    /// Records that hazardous outputs may still be on in `slot` without a
    /// confirmed off, and schedules a controlled power cycle `grace` from now
    /// (`None`: keep an existing schedule, else now) unless the off is
    /// confirmed first ([`confirm_off`](Self::confirm_off)).
    pub fn mark_unconfirmed(&mut self, slot: Slot, now: MonoTime, grace: Option<Duration>, why: &str) {
        let at = match grace {
            Some(g) => self.powercycle_at.map_or(now + g, |t| t.min(now + g)),
            None => self.powercycle_at.unwrap_or(now),
        };
        self.powercycle_at = Some(at);
        if self.unconfirmed_off.insert(slot) {
            tracing::error!(%slot, why, in_s = (at - now).as_secs_f64(),
                "HEAT/UV/pump may be on without a confirmed off: controlled power cycle scheduled unless an off succeeds");
        }
    }

    /// A re-probe replaces a quarantined slot that may still be heating
    /// (`Jammed { hot: true }`): keep it covered by the pending power cycle.
    pub fn keep_hot_unconfirmed(&mut self, slot: Slot, now: MonoTime) {
        if matches!(self.slots.get(&slot), Some(SlotKind::Jammed { hot: true, .. })) {
            self.mark_unconfirmed(slot, now, None, "jammed slot that may be heating re-probed");
        }
    }

    /// An all-off or init of `slot` succeeded: its outputs are known off.
    pub fn confirm_off(&mut self, slot: Slot) {
        if self.unconfirmed_off.remove(&slot) {
            tracing::info!(%slot, "off confirmed");
        }
    }

    pub fn new_lease_id(&mut self) -> LeaseId {
        self.next_lease = self.next_lease.wrapping_add(1);
        LeaseId(self.next_lease)
    }

    /// Quarantines `slot` (bus jam): the device there (if any) becomes
    /// `Faulted (bus jam)`; no all-off (selecting the slot jams the bus).
    /// Reports whether HEAT or UV may still be on there (`cfg` gives the TTL
    /// caps used when the remaining TTL is unknown).
    pub fn jam_slot(
        &mut self,
        slot: Slot,
        detail: &str,
        now: MonoTime,
        backoff: &[Duration],
        cfg: &chibio_api::safety::SafetyConfig,
    ) -> JamInfo {
        let (device, attempts, mut hot, manual_only) = match self.slots.get(&slot) {
            Some(SlotKind::Jammed {
                device,
                attempts,
                hot,
                manual_only,
                ..
            }) => (device.clone(), attempts + 1, *hot, *manual_only),
            Some(k) => (k.device().cloned(), 0, false, false),
            None => (None, 0, false, false),
        };
        let mut grace: Option<Duration> = None;
        let mut pumps = None;
        if let Some(d) = device.as_ref().and_then(|id| self.devices.get(id)) {
            if d.slot == Some(slot) {
                if let Some(g) = d.hazard(now, cfg) {
                    hot = true;
                    grace = Some(g);
                }
                // The emergency off writes only the reactor's PWM chip, not
                // the pump board: a running pump needs a confirmed all-off
                // (a later successful re-probe and init) or a power cycle.
                if !d.pumps.is_empty() || d.dirty.iter().any(|r| matches!(r, Resource::Pump(_))) {
                    pumps = grace;
                }
            }
        }
        if let Some(g) = pumps {
            self.mark_unconfirmed(slot, now, Some(g), "bus jam with a pump running");
        }
        let delay = backoff
            .get(attempts as usize)
            .or(backoff.last())
            .copied()
            .unwrap_or(Duration::from_secs(300));
        tracing::warn!(%slot, attempts, retry_in = ?delay, detail, "slot jams the bus: quarantined");
        if let Some(id) = &device {
            if let Some(d) = self.devices.get_mut(id) {
                if d.slot == Some(slot) {
                    if !matches!(
                        d.state,
                        ReactorState::Faulted {
                            reason: FaultReason::BusJam { .. }
                        }
                    ) {
                        // Handled by the jam path: `hot` / `pumps` above,
                        // the emergency off and the power cycle.
                        d.fault(FaultReason::BusJam {
                            detail: detail.to_string(),
                        })
                        .handled();
                    }
                    d.init_pending = false;
                }
            }
        }
        self.slots.insert(
            slot,
            SlotKind::Jammed {
                device,
                next_probe: now + delay,
                attempts,
                hot,
                manual_only,
            },
        );
        JamInfo { hot, grace }
    }

    /// Enters the pause (the watchdog stopped: the reactors lose power).
    /// Output bookkeeping is reset (the chips are off after the power loss;
    /// clients re-apply after the `boot_epoch` bump). Leases are kept.
    ///
    /// The reactors lose power only ≈ 1.5–2 s after the last toggle, so a
    /// short stop may leave outputs on: every slot with a hazardous output
    /// stays unconfirmed until the re-initialisation (which zeroes all
    /// channels) succeeds there, with at least `min_grace` before a power
    /// cycle.
    pub fn pause(&mut self, now: MonoTime, cfg: &chibio_api::safety::SafetyConfig, min_grace: Duration) {
        if !self.paused {
            self.paused = true;
            let mut hazards = Vec::new();
            for d in self.devices.values_mut() {
                let dropped = d.reset_outputs();
                if let (Some(s), Some(g)) = (d.slot, dropped.hazard(now, cfg)) {
                    hazards.push((s, g.max(min_grace)));
                }
                d.pass_pending = false;
            }
            for (s, g) in hazards {
                self.mark_unconfirmed(s, now, Some(g), "watchdog pause");
            }
        }
    }

    pub fn slot_statuses(&self, now: MonoTime) -> Vec<SlotStatus> {
        self.slots.iter().map(|(s, k)| k.status(*s, now)).collect()
    }

    pub fn infos(&self, now: MonoTime) -> Vec<ReactorInfo> {
        self.devices.values().map(|d| d.info(now)).collect()
    }
}
