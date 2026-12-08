//! The safety, maintenance and watchdog threads.

use std::sync::Arc;

use chibio_api::backend::Backend;
use chibio_api::hal::BusState;
use chibio_api::{DeviceId, Output, PumpId, Resource, Slot};
use chibio_clock::{MonoTime, WaitOutcome};

use crate::Inner;
use crate::scan::ScanReq;
use crate::state::SlotKind;

impl<B: Backend> Inner<B> {
    /// Sleeps until `t` or the stop signal; `false` if stopping.
    fn sleep_until(&self, t: MonoTime) -> bool {
        self.clock.wait_until(Some(t), Some(&self.stop)) == WaitOutcome::DeadlineReached
    }

    // -----------------------------------------------------------------
    // Safety thread (never touches the bus)
    // -----------------------------------------------------------------

    pub(crate) fn safety_loop(self: Arc<Self>) {
        let _p = self.clock.participant("hal-safety");
        let mut next = self.now();
        loop {
            next = next + self.cfg.safety_tick;
            let now = self.now();
            if next < now {
                next = now; // fell behind (e.g. suspended): don't burst
            }
            if !self.sleep_until(next) {
                return;
            }
            self.safety_tick();
        }
    }

    /// One safety tick: lease expiry, TTLs, pump stops, spin-up steps, the
    /// stale-IR rule; queues safety passes for devices that need one.
    pub(crate) fn safety_tick(self: &Arc<Self>) {
        let now = self.now();
        let wall = self.clock.wall();
        let cfg = &self.cfg.safety;
        let mut st = self.lock();
        let ids: Vec<DeviceId> = st.devices.keys().cloned().collect();
        for id in ids {
            let Some(d) = st.devices.get_mut(&id) else {
                continue;
            };
            let expired: Vec<_> = d
                .leases
                .iter()
                .filter(|(_, l)| l.expires <= now)
                .map(|(k, _)| *k)
                .collect();
            for l in expired {
                tracing::info!(device = %id, lease = %l, "lease expired: resources safed");
                d.drop_lease(l);
            }
            let ttl_out: Vec<Output> = d
                .outputs
                .iter()
                .filter(|(_, s)| s.ttl.is_some_and(|t| t <= now))
                .map(|(o, _)| *o)
                .collect();
            for o in ttl_out {
                tracing::debug!(device = %id, output = %o, "TTL expired");
                d.safe_resource(Resource::Output(o));
            }
            let done: Vec<PumpId> = d
                .pumps
                .iter()
                .filter(|(_, p)| p.until <= now)
                .map(|(p, _)| *p)
                .collect();
            for p in done {
                d.safe_resource(Resource::Pump(p));
            }
            if let Some(s) = d.outputs.get_mut(&Output::Stir) {
                if let Some(sp) = &mut s.spinup {
                    if sp.step_until <= now {
                        sp.idx += 1;
                        match sp.steps.get(sp.idx) {
                            Some((_, hold)) => sp.step_until = sp.step_until + *hold,
                            None => s.spinup = None,
                        }
                        d.dirty.insert(Resource::Output(Output::Stir));
                    }
                }
            }
            let heating = d.heating();
            if d.interlock.check_stale(cfg, now, wall, heating) {
                d.safe_resource(Resource::Output(Output::Heat));
            }
            if !d.is_ready() {
                d.dirty.clear();
                continue;
            }
            let due = d.interlock.read_due(cfg, &self.tuning, now, d.heating());
            if due || !d.dirty.is_empty() {
                self.request_pass(&mut st, &id);
            }
        }
    }

    // -----------------------------------------------------------------
    // Maintenance thread (bus recovery, re-probes, auto-scan, re-init)
    // -----------------------------------------------------------------

    pub(crate) fn maintenance_loop(self: Arc<Self>) {
        let _p = self.clock.participant("hal-maint");
        let mut last_recover: Option<MonoTime> = None;
        let mut reinit_at: Option<MonoTime> = None;
        let mut next_auto = self.cfg.auto_scan.map(|d| self.now() + d);
        loop {
            if !self.sleep_until(self.now() + self.cfg.safety_tick) {
                return;
            }
            let now = self.now();

            // Bus recovery: at most once per `bus_recover_interval` while the
            // bus is unusable.
            let bh = self.backend.bus_health();
            let unusable = {
                let mut st = self.lock();
                if bh.unusable_since.is_some() || bh.state == BusState::Fault {
                    st.bus_unusable_since.get_or_insert(now);
                }
                st.bus_unusable_since.is_some()
            };
            if unusable && last_recover.is_none_or(|t| now - t >= self.opts.bus_recover_interval) {
                last_recover = Some(now);
                match self.backend.recover_bus() {
                    Ok(()) => {
                        tracing::info!("bus recovered");
                        self.lock().bus_unusable_since = None;
                    }
                    Err(e) => tracing::warn!(error = %e, "bus recovery failed"),
                }
            }

            // After the watchdog was stopped, every reactor lost power: once
            // healthy again, wait for the boot delay and re-initialise all.
            {
                let mut st = self.lock();
                if st.watchdog_stopped
                    && self
                        .watchdog
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .kicking
                {
                    st.watchdog_stopped = false;
                    reinit_at = Some(now + self.cfg.watchdog.boot_wait);
                }
            }
            if reinit_at.is_some_and(|t| t <= now) {
                reinit_at = None;
                tracing::info!("watchdog resumed: re-initialising all reactors");
                let req = ScanReq {
                    force_reinit: true,
                    ..ScanReq::all()
                };
                if let Err(e) = self.run_scan(req, false) {
                    tracing::warn!(error = %e, "re-initialisation scan failed");
                }
            }

            // Backed-off re-probes of quarantined slots: the only place a
            // jammed slot is selected.
            let due: Vec<Slot> = self
                .lock()
                .slots
                .iter()
                .filter(
                    |(_, k)| matches!(k, SlotKind::Jammed { next_probe, .. } if *next_probe <= now),
                )
                .map(|(s, _)| *s)
                .collect();
            for s in due {
                tracing::info!(slot = %s, "re-probing quarantined slot");
                let req = ScanReq {
                    only: Some(vec![s]),
                    force_probe: vec![s],
                    force_reinit: false,
                };
                if let Err(e) = self.run_scan(req, false) {
                    tracing::warn!(slot = %s, error = %e, "re-probe failed");
                }
            }

            if let (Some(t), Some(period)) = (next_auto, self.cfg.auto_scan) {
                if t <= now {
                    next_auto = Some(now + period);
                    if let Err(e) = self.run_scan(ScanReq::all(), true) {
                        tracing::warn!(error = %e, "automatic scan failed");
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------
    // Watchdog thread (§5.2.6)
    // -----------------------------------------------------------------

    pub(crate) fn watchdog_loop(self: Arc<Self>) {
        let _p = self.clock.participant("hal-watchdog");
        let wd = &self.cfg.watchdog;
        let mut pin_error = false;
        let mut set_pin = |high: bool| match self.backend.set_watchdog_pin(high) {
            Ok(()) => pin_error = false,
            Err(e) => {
                if !pin_error {
                    tracing::error!(error = %e, "cannot drive the watchdog pin");
                }
                pin_error = true;
            }
        };
        loop {
            let now = self.now();
            match self.gate(now) {
                Ok(()) => {
                    {
                        let mut w = self.watchdog.lock().unwrap_or_else(|e| e.into_inner());
                        if !w.kicking {
                            tracing::info!("watchdog toggling");
                        }
                        w.kicking = true;
                        w.stopped_reason = None;
                    }
                    set_pin(true);
                    if !self.sleep_until(self.now() + wd.high) {
                        break;
                    }
                    set_pin(false);
                    self.watchdog
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .kicks += 1;
                    if !self.sleep_until(self.now() + wd.low) {
                        break;
                    }
                }
                Err(reason) => {
                    {
                        let mut w = self.watchdog.lock().unwrap_or_else(|e| e.into_inner());
                        if w.kicking || w.stopped_reason.is_none() {
                            tracing::error!(%reason, "HAL unhealthy: watchdog stopped (reactors lose power)");
                        }
                        w.kicking = false;
                        w.stopped_reason = Some(reason);
                    }
                    self.lock().watchdog_stopped = true;
                    if !self.sleep_until(self.now() + wd.high + wd.low) {
                        break;
                    }
                }
            }
        }
        set_pin(false);
        let mut w = self.watchdog.lock().unwrap_or_else(|e| e.into_inner());
        w.kicking = false;
        w.stopped_reason = Some("HAL shut down".into());
    }
}
