//! Reactor operations: the [`Reactor`] handle, the safety pass, chip
//! initialisation and the admin operations.

use std::sync::Arc;
use std::time::Duration;

use chibio_api::backend::{
    Backend, BackendError, PumpDrive, SlotBackend, SpectrumShot, TempSensor,
};
use chibio_api::hal::{
    BandReading, FaultReason, HalError, HalResult, LeaseGrant, OutputLevel, Reactor, ReactorInfo,
    ReactorState, Spectrum, SpectrumRequest, Temperatures,
};
use chibio_api::safety::stir_spinup;
use chibio_api::{DeviceId, Direction, LeaseId, Output, PumpId, Resource, Slot};

use crate::interlock::Reading;
use crate::state::{Lease, OutState, Spinup, drive};
use crate::{Inner, OpError, envelope, scan};

/// A [`Reactor`] handle: routes every call by device ID.
pub struct ReactorHandle<B: Backend> {
    inner: Arc<Inner<B>>,
    id: DeviceId,
}

impl<B: Backend> ReactorHandle<B> {
    pub(crate) fn new(inner: Arc<Inner<B>>, id: DeviceId) -> Self {
        ReactorHandle { inner, id }
    }
}

fn covers(l: &Lease, lease: LeaseId, r: Resource) -> Result<(), HalError> {
    if l.resources.contains(&r) {
        Ok(())
    } else {
        Err(HalError::NotLeased { lease, resource: r })
    }
}

/// One planned output change of a `set_outputs` call.
struct Planned {
    output: Output,
    level: f64,
    /// The value to write now (`None`: keep the current spin-up step).
    write: Option<f64>,
    spinup: Option<Spinup>,
}

impl<B: Backend> Reactor for ReactorHandle<B> {
    fn device_id(&self) -> &DeviceId {
        &self.id
    }

    fn info(&self) -> HalResult<ReactorInfo> {
        let now = self.inner.now();
        Ok(self.inner.lock().device(&self.id)?.info(now))
    }

    fn acquire(
        &self,
        holder: &str,
        resources: &[Resource],
        duration: Duration,
    ) -> HalResult<LeaseGrant> {
        let i = &self.inner;
        i.check_running()?;
        envelope::holder(holder)?;
        envelope::resources(resources)?;
        envelope::lease_duration(&i.cfg.safety, duration)?;
        let now = i.now();
        let mut st = i.lock();
        let lease = st.new_lease_id();
        let d = st.device_mut(&self.id)?;
        if let Some(e) = d.not_ready_error() {
            return Err(e);
        }
        // Reap expired leases first (they do not conflict).
        let expired: Vec<_> = d
            .leases
            .iter()
            .filter(|(_, l)| l.expires <= now)
            .map(|(k, _)| *k)
            .collect();
        for l in &expired {
            d.drop_lease(*l);
        }
        for r in resources {
            if let Some(l) = d.leases.values().find(|l| l.resources.contains(r)) {
                let e = HalError::LeaseConflict {
                    resource: *r,
                    holder: l.holder.clone(),
                };
                if !expired.is_empty() {
                    i.request_pass(&mut st, &self.id);
                }
                return Err(e);
            }
        }
        d.leases.insert(
            lease,
            Lease {
                holder: holder.to_string(),
                resources: resources.to_vec(),
                expires: now + duration,
            },
        );
        let boot_epoch = d.boot_epoch;
        if !expired.is_empty() {
            i.request_pass(&mut st, &self.id);
        }
        tracing::debug!(device = %self.id, %lease, holder, ?resources, "lease acquired");
        Ok(LeaseGrant {
            lease,
            duration,
            boot_epoch,
        })
    }

    fn renew(&self, lease: LeaseId, duration: Duration) -> HalResult<LeaseGrant> {
        let i = &self.inner;
        i.check_running()?;
        envelope::lease_duration(&i.cfg.safety, duration)?;
        {
            let now = i.now();
            let mut st = i.lock();
            let d = st.device_mut(&self.id)?;
            if let Some(e) = d.not_ready_error() {
                return Err(e);
            }
            if d.live_lease(lease, now).is_err() {
                if d.drop_lease(lease) {
                    i.request_pass(&mut st, &self.id);
                }
                return Err(HalError::LeaseExpired { lease });
            }
            if let Some(l) = d.leases.get_mut(&lease) {
                l.expires = now + duration;
            }
        }
        // Power-loss check (§5.2.5): re-initialise if the chips were reset.
        let id = self.id.clone();
        let boot_epoch = i.device_op(&self.id, "renew", move |inner, sb, slot| {
            if sb.power_lost()? {
                tracing::warn!(device = %id, %slot, "power loss detected: re-initialising");
                inner.lock().device_mut(&id)?.init_pending = true;
                inner.init_device(sb, slot, &id)?;
            }
            Ok(inner.lock().device(&id)?.boot_epoch)
        })?;
        Ok(LeaseGrant {
            lease,
            duration,
            boot_epoch,
        })
    }

    fn release(&self, lease: LeaseId) -> HalResult<()> {
        let i = &self.inner;
        i.check_running()?;
        let now = i.now();
        let pass = {
            let mut st = i.lock();
            let d = st.device_mut(&self.id)?;
            let live = d.live_lease(lease, now).is_ok();
            if !d.drop_lease(lease) {
                return Err(HalError::LeaseExpired { lease });
            }
            let p = i.pass_now(&mut st, &self.id);
            if !live {
                return Err(HalError::LeaseExpired { lease });
            }
            p
        };
        match pass {
            Some(p) => i.wait(&p),
            None => Ok(()),
        }
    }

    fn set_outputs(
        &self,
        lease: LeaseId,
        levels: &[OutputLevel],
        ttl: Option<Duration>,
    ) -> HalResult<()> {
        let i = &self.inner;
        envelope::set_outputs(&i.cfg.safety, levels, ttl)?;
        let levels = levels.to_vec();
        let id = self.id.clone();
        i.device_op(&self.id, "set_outputs", move |inner, sb, _slot| {
            let now = inner.now();
            let wall = inner.clock.wall();
            let cfg = &inner.cfg.safety;
            // Validate against leases and the interlock; plan the writes.
            let plan: Vec<Planned> = {
                let mut st = inner.lock();
                let d = st.device_mut(&id)?;
                let l = d.live_lease(lease, now)?;
                for lv in &levels {
                    covers(l, lease, Resource::Output(lv.output))?;
                }
                if levels
                    .iter()
                    .any(|l| l.output == Output::Heat && l.level > 0.0)
                {
                    d.interlock.heater_allowed()?;
                    if d.interlock.check_before_heating(cfg, now, wall) {
                        d.safe_resource(Resource::Output(Output::Heat));
                        let e = d.interlock.heater_allowed().unwrap_err();
                        inner.request_pass(&mut st, &id);
                        return Err(e.into());
                    }
                }
                levels
                    .iter()
                    .map(|lv| {
                        let (write, spinup) = match (lv.output, d.outputs.get(&lv.output)) {
                            (Output::Stir, cur) if lv.level > 0.0 => {
                                match cur.and_then(|c| c.spinup.clone()) {
                                    // Spinning up: replace the target (and the step list).
                                    Some(sp) => {
                                        let steps = stir_spinup(lv.level);
                                        if sp.idx < steps.len() {
                                            (
                                                None,
                                                Some(Spinup {
                                                    steps,
                                                    idx: sp.idx,
                                                    step_until: sp.step_until,
                                                }),
                                            )
                                        } else {
                                            (Some(lv.level), None)
                                        }
                                    }
                                    // Running: change directly.
                                    None if cur.is_some() => (Some(lv.level), None),
                                    // From standstill: legacy spin-up.
                                    None => {
                                        let steps = stir_spinup(lv.level);
                                        let (first, hold) = steps[0];
                                        (
                                            Some(first),
                                            Some(Spinup {
                                                steps,
                                                idx: 0,
                                                step_until: now + hold,
                                            }),
                                        )
                                    }
                                }
                            }
                            _ => (Some(lv.level), None),
                        };
                        Planned {
                            output: lv.output,
                            level: lv.level,
                            write,
                            spinup,
                        }
                    })
                    .collect()
            };
            // Apply in order.
            let mut applied = 0;
            let mut err = None;
            for p in &plan {
                if let Some(v) = p.write {
                    if let Err(e) = sb.set_output(p.output, v) {
                        err = Some(e);
                        break;
                    }
                }
                applied += 1;
            }
            // Record (unless the lease was revoked meanwhile: then the safe
            // value wins and the safety pass re-writes it).
            let mut st = inner.lock();
            let d = st.device_mut(&id)?;
            if d.is_ready() && d.live_lease(lease, now).is_ok() {
                // The interlock may have tripped during the unlocked write
                // (e.g. the stale-reading rule): then the heater write must
                // not be recorded; safing it makes the next pass write 0.
                let mut heat_blocked = None;
                for p in plan.into_iter().take(applied) {
                    if p.output == Output::Heat && p.level > 0.0 {
                        if let Err(e) = d.interlock.heater_allowed() {
                            d.safe_resource(Resource::Output(Output::Heat));
                            heat_blocked = Some(e);
                            continue;
                        }
                    }
                    if p.level > 0.0 {
                        if p.output == Output::Heat && !d.heating() {
                            d.interlock.heat_on_since = Some(now);
                        }
                        let ttl = ttl.map(|t| now + t);
                        d.outputs.insert(
                            p.output,
                            OutState {
                                level: p.level,
                                ttl,
                                spinup: p.spinup,
                            },
                        );
                    } else {
                        d.safe_resource(Resource::Output(p.output));
                        d.dirty.remove(&Resource::Output(p.output));
                    }
                }
                if err.is_some() {
                    d.dirty.insert(Resource::Output(levels[applied].output));
                }
                if let Some(e) = heat_blocked {
                    inner.request_pass(&mut st, &id);
                    return Err(e.into());
                }
            } else {
                for lv in &levels {
                    d.dirty.insert(Resource::Output(lv.output));
                }
                inner.request_pass(&mut st, &id);
            }
            match err {
                Some(e) => Err(e.into()),
                None => Ok(()),
            }
        })
    }

    fn run_pump(
        &self,
        lease: LeaseId,
        pump: PumpId,
        direction: Direction,
        duration: Duration,
    ) -> HalResult<()> {
        let i = &self.inner;
        envelope::pump_duration(&i.cfg.safety, duration)?;
        let id = self.id.clone();
        i.device_op(&self.id, "run_pump", move |inner, sb, _slot| {
            let now = inner.now();
            {
                let st = inner.lock();
                let l = st.device(&id)?.live_lease(lease, now)?;
                covers(l, lease, Resource::Pump(pump))?;
            }
            let drv = if duration.is_zero() {
                PumpDrive::Off
            } else {
                drive(direction)
            };
            let r = sb.set_pump(pump, drv);
            let mut st = inner.lock();
            let d = st.device_mut(&id)?;
            if r.is_ok() && d.is_ready() && d.live_lease(lease, now).is_ok() {
                if duration.is_zero() {
                    d.pumps.remove(&pump);
                } else {
                    d.pumps.insert(
                        pump,
                        crate::state::PumpState {
                            dir: direction,
                            until: now + duration,
                        },
                    );
                }
            } else {
                d.dirty.insert(Resource::Pump(pump));
                inner.request_pass(&mut st, &id);
            }
            r.map_err(OpError::from)
        })
    }

    fn stop_pumps(&self, lease: LeaseId) -> HalResult<()> {
        let id = self.id.clone();
        self.inner
            .device_op(&self.id, "stop_pumps", move |inner, sb, _slot| {
                let now = inner.now();
                let pumps: Vec<PumpId> = {
                    let st = inner.lock();
                    let l = st.device(&id)?.live_lease(lease, now)?;
                    l.resources
                        .iter()
                        .filter_map(|r| {
                            if let Resource::Pump(p) = r {
                                Some(*p)
                            } else {
                                None
                            }
                        })
                        .collect()
                };
                let mut first_err = None;
                for p in pumps {
                    let r = sb.set_pump(p, PumpDrive::Off);
                    let mut st = inner.lock();
                    let d = st.device_mut(&id)?;
                    d.pumps.remove(&p);
                    if let Err(e) = r {
                        d.dirty.insert(Resource::Pump(p));
                        first_err.get_or_insert(e);
                    }
                }
                match first_err {
                    Some(e) => {
                        inner.request_pass(&mut inner.lock(), &id);
                        Err(e.into())
                    }
                    None => Ok(()),
                }
            })
    }

    fn read_temperatures(&self) -> HalResult<Temperatures> {
        let id = self.id.clone();
        self.inner
            .device_op(&self.id, "read_temperatures", move |inner, sb, _slot| {
                let int = sb.read_temperature(TempSensor::Internal);
                let ext = sb.read_temperature(TempSensor::External);
                let ir = sb.read_temperature(TempSensor::Ir);
                // Slot- or bus-level errors win over everything else.
                for r in [&int, &ext, &ir] {
                    if let Err(e @ (BackendError::BusJam { .. } | BackendError::Mux { .. })) = r {
                        return Err(e.clone().into());
                    }
                }
                let (reading, prev) = inner.feed_ir(&id, ir.as_ref().ok().copied());
                let (ir_val, ir_glitch) = match reading {
                    Reading::Failed => (None, false),
                    Reading::Glitch(raw) => {
                        tracing::debug!(device = %id, raw, "IR glitch discarded");
                        (prev, true)
                    }
                    Reading::Good(v) | Reading::Implausible { value: v, .. } => (Some(v), false),
                };
                if let (Err(e), Ok(_)) = (&int, &ir) {
                    return Err(OpError::Fault(FaultReason::InternalThermometer {
                        detail: e.to_string(),
                    }));
                }
                if let (Err(e), Err(_), Err(_)) = (&int, &ext, &ir) {
                    return Err(e.clone().into());
                }
                Ok(Temperatures {
                    internal: int.ok(),
                    external: ext.ok(),
                    ir: ir_val,
                    ir_glitch,
                })
            })
    }

    fn measure_spectrum(&self, req: &SpectrumRequest) -> HalResult<Spectrum> {
        envelope::spectrum(req)?;
        let req = req.clone();
        let id = self.id.clone();
        self.inner.device_op(&self.id, "measure_spectrum", move |inner, sb, slot| {
            // 1. Remember and plan the illumination changes.
            let (changes, boot_epoch) = {
                let st = inner.lock();
                let d = st.device(&id)?;
                let eff = |o: Output| d.outputs.get(&o).map(|s| s.effective()).unwrap_or(0.0);
                let mut ch: Vec<(Output, f64)> = req.illumination.iter().map(|l| (l.output, l.level)).collect();
                if req.exclusive_optics {
                    for o in Output::ALL {
                        if o.is_optical() && !ch.iter().any(|c| c.0 == o) && eff(o) != 0.0 {
                            ch.push((o, 0.0));
                        }
                    }
                }
                (ch, d.boot_epoch)
            };
            // 2./3. Illuminate and measure.
            let mut touched = Vec::new();
            let result = (|| -> Result<(Vec<u16>, bool), OpError> {
                for (o, l) in &changes {
                    touched.push(*o);
                    sb.set_output(*o, *l)?;
                }
                let mut counts = Vec::with_capacity(req.bands.len());
                let mut saturated = false;
                for chunk in req.bands.chunks(envelope::BANDS_PER_SHOT) {
                    let shot = SpectrumShot { bands: chunk.to_vec(), gain: req.gain, steps: req.steps };
                    let r = sb.read_spectrum(&shot)?;
                    if r.counts.len() != chunk.len() {
                        return Err(HalError::Internal {
                            message: format!("backend returned {} counts for {} bands", r.counts.len(), chunk.len()),
                        }
                        .into());
                    }
                    counts.extend(r.counts);
                    saturated |= r.saturated;
                }
                Ok((counts, saturated))
            })();
            // 4. Restore every touched output to its *current* desired level,
            //    also on failure (a TTL/lease expiry meanwhile is honoured).
            let mut restore_err = None;
            for o in touched {
                let v = inner.lock().device(&id).ok().and_then(|d| d.outputs.get(&o).map(|s| s.effective())).unwrap_or(0.0);
                if let Err(e) = sb.set_output(o, v) {
                    tracing::warn!(device = %id, output = %o, error = %e, "restoring output after measurement failed");
                    if let Ok(d) = inner.lock().device_mut(&id) {
                        d.dirty.insert(Resource::Output(o));
                    }
                    restore_err.get_or_insert(e);
                }
            }
            let (counts, saturated) = result?;
            if let Some(e) = restore_err {
                return Err(e.into());
            }
            Ok(Spectrum {
                readings: req.bands.iter().zip(counts).map(|(b, c)| BandReading { band: *b, counts: c }).collect(),
                gain: req.gain,
                steps: req.steps,
                saturated,
                slot,
                boot_epoch,
            })
        })
    }
}

impl<B: Backend> Inner<B> {
    /// Feeds an IR read attempt to the interlock; on a trip HEAT is safed
    /// and a pass queued. Returns the classification and the previous good
    /// value (for the glitch filter).
    pub(crate) fn feed_ir(
        self: &Arc<Self>,
        id: &DeviceId,
        raw: Option<f64>,
    ) -> (Reading, Option<f64>) {
        let now = self.now();
        let wall = self.clock.wall();
        let mut st = self.lock();
        let Some(d) = st.devices.get_mut(id) else {
            return (Reading::Failed, None);
        };
        let prev = d.interlock.last_good.map(|(v, _)| v);
        let heating = d.heating();
        let (r, tripped) =
            d.interlock
                .on_read(&self.cfg.safety, &self.tuning, raw, now, wall, heating);
        if tripped {
            d.safe_resource(Resource::Output(Output::Heat));
            self.request_pass(&mut st, id);
        }
        (r, prev)
    }

    /// The safety pass (front of the queue): interlock read if due, then
    /// write every dirty resource's desired value.
    pub(crate) fn safety_pass(
        self: &Arc<Self>,
        sb: &mut B::Slot,
        slot: Slot,
        id: &DeviceId,
    ) -> HalResult<()> {
        let due = {
            let mut st = self.lock();
            let paused = st.paused;
            let Some(d) = st.devices.get_mut(id) else {
                return Ok(());
            };
            d.pass_pending = false;
            if paused || !d.is_ready() || d.slot != Some(slot) || d.init_pending {
                return Ok(());
            }
            d.interlock
                .read_due(&self.cfg.safety, &self.tuning, self.now(), d.heating())
        };
        let r = (|| -> Result<(), OpError> {
            let mut read_err = None;
            if due {
                let raw = sb.read_temperature(TempSensor::Ir);
                self.feed_ir(id, raw.as_ref().ok().copied());
                if let Err(e) = raw {
                    if matches!(e, BackendError::BusJam { .. } | BackendError::Mux { .. }) {
                        return Err(e.into());
                    }
                    read_err = Some(e);
                }
            }
            loop {
                let next = {
                    let mut st = self.lock();
                    let Some(d) = st.devices.get_mut(id) else {
                        return Ok(());
                    };
                    if !d.is_ready() {
                        return Ok(());
                    }
                    let Some(r) = d.dirty.pop_first() else { break };
                    let v = match r {
                        Resource::Output(o) => {
                            Ok(d.outputs.get(&o).map(|s| s.effective()).unwrap_or(0.0))
                        }
                        Resource::Pump(p) => Err(d
                            .pumps
                            .get(&p)
                            .map(|s| drive(s.dir))
                            .unwrap_or(PumpDrive::Off)),
                    };
                    (r, v)
                };
                let res = match next {
                    (Resource::Output(o), Ok(v)) => sb.set_output(o, v),
                    (Resource::Pump(p), Err(dr)) => sb.set_pump(p, dr),
                    _ => unreachable!("value kind matches resource kind"),
                };
                if let Err(e) = res {
                    if let Some(d) = self.lock().devices.get_mut(id) {
                        d.dirty.insert(next.0);
                    }
                    return Err(e.into());
                }
            }
            // A failed interlock read is handled by the stale rule; it does
            // not count towards the failure counter (and is no success).
            match read_err {
                Some(e) => Err(HalError::Bus {
                    message: format!("interlock IR read failed: {e}"),
                }
                .into()),
                None => Ok(()),
            }
        })();
        let r = self.finish(id, slot, sb, r);
        if let Err(e) = &r {
            tracing::warn!(device = %id, %slot, error = %e, "safety pass failed (will retry)");
        }
        r
    }

    /// (Re)initialises the chips of `id` in `slot` (on the executor):
    /// Ready, `boot_epoch` + 1, outputs forgotten (they are off now).
    pub(crate) fn init_device(
        self: &Arc<Self>,
        sb: &mut B::Slot,
        slot: Slot,
        id: &DeviceId,
    ) -> Result<(), OpError> {
        {
            let st = self.lock();
            match st.devices.get(id) {
                Some(d) if d.slot == Some(slot) && d.init_pending => {}
                _ => return Ok(()),
            }
        }
        match sb.init() {
            Ok(si) => {
                let wall = self.clock.wall();
                let mut st = self.lock();
                st.bus_unusable_since = None;
                st.confirm_off(slot);
                if let Some(d) = st.devices.get_mut(id) {
                    d.state = ReactorState::Ready;
                    d.boot_epoch += 1;
                    d.led_version = Some(si.led_version);
                    // `init` set every channel to 0.
                    d.reset_outputs().handled();
                    d.consecutive_failures = 0;
                    d.last_ok = Some(wall);
                    d.init_pending = false;
                    tracing::info!(device = %id, %slot, boot_epoch = d.boot_epoch, led = ?si.led_version, "reactor initialised");
                    if si.led_version_guessed {
                        tracing::warn!(device = %id, "LED board version ambiguous; assuming V1 (legacy)");
                    }
                }
                Ok(())
            }
            Err(BackendError::BusJam { detail }) => {
                self.on_jam(slot, &detail, sb);
                Err(HalError::Bus {
                    message: format!("slot jams the bus: {detail}"),
                }
                .into())
            }
            Err(e) => {
                let reason = FaultReason::InitFailed {
                    detail: e.to_string(),
                };
                let now = self.now();
                let hazard = {
                    let mut st = self.lock();
                    if matches!(e, BackendError::Mux { .. }) {
                        st.bus_unusable_since.get_or_insert(now);
                    }
                    st.devices.get_mut(id).and_then(|d| {
                        d.init_pending = false;
                        d.fault(reason.clone()).hazard(now, &self.cfg.safety)
                    })
                };
                // (The scan that queued the init marked a hazardous slot
                // `unconfirmed_off` already; a successful off confirms it.)
                if !matches!(e, BackendError::Mux { .. }) {
                    let _ = self.off_or_escalate(sb, slot, hazard, "init failed");
                } else if let Some(g) = hazard {
                    self.lock().mark_unconfirmed(slot, now, Some(g), "init failed (bus unusable)");
                }
                Err(HalError::Faulted {
                    device_id: id.clone(),
                    reason,
                }
                .into())
            }
        }
    }

    pub(crate) fn force_release(
        self: &Arc<Self>,
        id: &DeviceId,
        prefix: Option<&str>,
    ) -> HalResult<u32> {
        let pass = {
            let mut st = self.lock();
            let d = st.device_mut(id)?;
            let ids: Vec<_> = d
                .leases
                .iter()
                .filter(|(_, l)| prefix.is_none_or(|p| l.holder.starts_with(p)))
                .map(|(k, _)| *k)
                .collect();
            for l in &ids {
                d.drop_lease(*l);
            }
            tracing::info!(device = %id, n = ids.len(), ?prefix, "leases force-released");
            (ids.len() as u32, self.pass_now(&mut st, id))
        };
        if let Some(p) = pass.1 {
            self.wait(&p)?;
        }
        Ok(pass.0)
    }

    /// Submits an all-off job for the device in `slot` (bypassing the Ready
    /// check; never for a jammed slot).
    fn submit_all_off(
        self: &Arc<Self>,
        slot: Slot,
    ) -> std::sync::Arc<crate::oneshot::OneShot<HalResult<()>>> {
        self.submit_slot(slot, "all_off", true, move |inner, sb| {
            let r = sb.all_off();
            if r.is_ok() {
                inner.lock().confirm_off(slot);
            }
            r.map_err(|e| {
                // Hardware state unknown: let the safety pass retry.
                let mut st = inner.lock();
                if let Some(id) = st.slots.get(&slot).and_then(|k| k.device()).cloned() {
                    if let Some(d) = st.devices.get_mut(&id) {
                        d.dirty.extend(Resource::all());
                    }
                }
                HalError::Bus {
                    message: e.to_string(),
                }
            })
        })
    }

    pub(crate) fn all_off_device(self: &Arc<Self>, id: &DeviceId) -> HalResult<()> {
        let job = {
            let mut st = self.lock();
            let d = st.device_mut(id)?;
            d.leases.clear();
            // A failed all-off below marks everything dirty again (the
            // safety pass retries, and a later fault sees the hazard); a
            // paused or jammed slot is covered by its own path.
            d.reset_outputs().handled();
            let slot = d.slot;
            match slot {
                // While paused the reactors are (being) powered down: off anyway.
                _ if st.paused => None,
                Some(s)
                    if !matches!(
                        st.slots.get(&s),
                        Some(crate::state::SlotKind::Jammed { .. })
                    ) =>
                {
                    Some(self.submit_all_off(s))
                }
                _ => None,
            }
        };
        match job {
            Some(j) => self.wait(&j),
            None => Ok(()),
        }
    }

    pub(crate) fn all_off_everywhere(self: &Arc<Self>) -> HalResult<()> {
        let jobs: Vec<_> = {
            let mut st = self.lock();
            for d in st.devices.values_mut() {
                d.leases.clear();
                // As in `all_off_device`.
                d.reset_outputs().handled();
            }
            let paused = st.paused;
            let slots: Vec<Slot> = st
                .slots
                .iter()
                .filter(|(_, k)| {
                    // While paused the reactors are (being) powered down.
                    !paused
                        && !matches!(
                            k,
                            crate::state::SlotKind::Empty | crate::state::SlotKind::Jammed { .. }
                        )
                })
                .map(|(s, _)| *s)
                .collect();
            slots.into_iter().map(|s| self.submit_all_off(s)).collect()
        };
        let mut first = Ok(());
        for j in jobs {
            if let Err(e) = self.wait(&j) {
                if first.is_ok() {
                    first = Err(e);
                }
            }
        }
        first
    }

    pub(crate) fn reset_fault(self: &Arc<Self>, id: &DeviceId) -> HalResult<ReactorInfo> {
        let force: Vec<Slot> = {
            let st = self.lock();
            let d = st.device(id)?;
            if d.is_ready() {
                return Ok(d.info(self.now()));
            }
            // A jammed slot of this device is re-probed now.
            st.slots
                .iter()
                .filter(|(_, k)| matches!(k, crate::state::SlotKind::Jammed { device: Some(x), .. } if x == id))
                .map(|(s, _)| *s)
                .collect()
        };
        self.run_scan(
            scan::ScanReq {
                force_probe: force,
                ..scan::ScanReq::all()
            },
            false,
        )?;
        let st = self.lock();
        let d = st.device(id)?;
        match d.not_ready_error() {
            None => Ok(d.info(self.now())),
            Some(e) => Err(e),
        }
    }

    pub(crate) fn reset_heater_lock(self: &Arc<Self>, id: &DeviceId) -> HalResult<()> {
        {
            let st = self.lock();
            let d = st.device(id)?;
            if !d.interlock.is_locked() {
                return Ok(());
            }
        }
        let id2 = id.clone();
        self.device_op(id, "reset_heater_lock", move |inner, sb, _slot| {
            let raw = sb.read_temperature(TempSensor::Ir);
            let (r, _) = inner.feed_ir(&id2, raw.as_ref().ok().copied());
            let mut st = inner.lock();
            let d = st.device_mut(&id2)?;
            d.interlock.admin_reset(&inner.cfg.safety, &r)?;
            Ok(())
        })
    }
}
