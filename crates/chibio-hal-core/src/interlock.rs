//! The thermal interlock of one reactor (docs/SAFETY.md §3) and the legacy IR
//! glitch filter. Pure state machine: no I/O, time passed in.

use std::collections::VecDeque;
use std::time::Duration;

use chibio_api::hal::HalError;
use chibio_api::safety::{HeaterLock, HeaterLockReason, SafetyConfig, legacy};
use chibio_clock::{EpochMs, MonoTime};

/// Core-side interlock tuning that is not part of `SafetyConfig`.
#[derive(Clone, Debug)]
pub(crate) struct InterlockTuning {
    /// How long after a trip the HAL keeps reading IR on its own (10 min).
    pub locked_read_window: Duration,
    /// A previous good value older than this is not used for jump detection
    /// (30 s).
    pub jump_reference_age: Duration,
}

/// Classification of one IR read attempt (docs/SAFETY.md §3.2).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Reading {
    /// Backend error.
    Failed,
    /// Raw value above 100 °C: discarded by the legacy filter (a failed read).
    Glitch(f64),
    /// Out of the plausible range, or a jump.
    Implausible {
        value: f64,
        previous: Option<f64>,
        detail: String,
    },
    Good(f64),
}

#[derive(Clone, Debug)]
struct Lock {
    reason: HeaterLockReason,
    since: EpochMs,
    since_mono: MonoTime,
    trips_in_window: u32,
    latched: bool,
    /// Consecutive good reads since the trip.
    good_reads: u32,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Interlock {
    /// Last IR read attempt (any outcome).
    pub last_attempt: Option<MonoTime>,
    /// Last good read: value and time.
    pub last_good: Option<(f64, MonoTime)>,
    /// When HEAT last went from 0 to > 0 (None while HEAT = 0).
    pub heat_on_since: Option<MonoTime>,
    lock: Option<Lock>,
    trips: VecDeque<MonoTime>,
}

impl Interlock {
    /// Classifies a raw reading (`None` = backend error).
    pub(crate) fn classify(
        &self,
        cfg: &SafetyConfig,
        t: &InterlockTuning,
        raw: Option<f64>,
        now: MonoTime,
    ) -> Reading {
        let Some(v) = raw else { return Reading::Failed };
        if !v.is_finite() {
            return Reading::Implausible {
                value: v,
                previous: self.prev(t, now),
                detail: "non-finite reading".into(),
            };
        }
        if v > legacy::IR_GLITCH_ABOVE_C {
            return Reading::Glitch(v);
        }
        if v < cfg.plausible_min_c || v > cfg.plausible_max_c {
            return Reading::Implausible {
                value: v,
                previous: self.prev(t, now),
                detail: format!(
                    "outside the plausible range [{}, {}] °C",
                    cfg.plausible_min_c, cfg.plausible_max_c
                ),
            };
        }
        if let Some(p) = self.prev(t, now) {
            if (v - p).abs() > cfg.max_jump_c {
                return Reading::Implausible {
                    value: v,
                    previous: Some(p),
                    detail: format!(
                        "jump of {:.2} °C exceeds {} °C",
                        (v - p).abs(),
                        cfg.max_jump_c
                    ),
                };
            }
        }
        Reading::Good(v)
    }

    fn prev(&self, t: &InterlockTuning, now: MonoTime) -> Option<f64> {
        self.last_good
            .filter(|(_, at)| now - *at < t.jump_reference_age)
            .map(|(v, _)| v)
    }

    /// Feeds one IR read attempt. `heating`: HEAT > 0 right now. Returns the
    /// classification and whether this read tripped the interlock (the
    /// caller must then switch HEAT off).
    pub(crate) fn on_read(
        &mut self,
        cfg: &SafetyConfig,
        t: &InterlockTuning,
        raw: Option<f64>,
        now: MonoTime,
        wall: EpochMs,
        heating: bool,
    ) -> (Reading, bool) {
        let r = self.classify(cfg, t, raw, now);
        self.last_attempt = Some(now);
        let mut tripped = false;
        match &r {
            Reading::Good(v) => {
                let v = *v;
                self.last_good = Some((v, now));
                if let Some(l) = &mut self.lock {
                    l.good_reads += 1;
                    if !l.latched && clearing_condition(cfg, l, v) {
                        tracing::info!(reason = ?l.reason, ir_c = v, "heater lock cleared");
                        self.lock = None;
                    }
                }
                if heating && v > cfg.heater_cutoff_c {
                    self.trip(
                        cfg,
                        HeaterLockReason::OverTemperature {
                            ir_c: v,
                            cutoff_c: cfg.heater_cutoff_c,
                        },
                        now,
                        wall,
                    );
                    tripped = true;
                }
            }
            Reading::Implausible {
                value,
                previous,
                detail,
            } => {
                if let Some(l) = &mut self.lock {
                    l.good_reads = 0;
                }
                if heating {
                    let reason = HeaterLockReason::Implausible {
                        value_c: *value,
                        previous_c: *previous,
                        detail: detail.clone(),
                    };
                    self.trip(cfg, reason, now, wall);
                    tripped = true;
                }
            }
            Reading::Failed | Reading::Glitch(_) => {
                if let Some(l) = &mut self.lock {
                    l.good_reads = 0;
                }
            }
        }
        (r, tripped)
    }

    /// The stale-reading rule: while heating, no good read for
    /// `ir_stale_after` counted from the later of heat-on and the last good
    /// read. Returns `true` if it tripped.
    pub(crate) fn check_stale(
        &mut self,
        cfg: &SafetyConfig,
        now: MonoTime,
        wall: EpochMs,
        heating: bool,
    ) -> bool {
        if !heating || self.lock.is_some() {
            return false;
        }
        let Some(on) = self.heat_on_since else {
            return false;
        };
        let since = match self.last_good {
            Some((_, g)) if g > on => g,
            _ => on,
        };
        if now - since >= cfg.ir_stale_after {
            let age = self
                .last_good
                .map(|(_, g)| (now - g).as_secs_f64())
                .unwrap_or((now - on).as_secs_f64());
            self.trip(
                cfg,
                HeaterLockReason::StaleReading {
                    last_good_age_s: age,
                },
                now,
                wall,
            );
            return true;
        }
        false
    }

    /// Pre-heat check: a fresh good read above the cut-off refuses (and
    /// trips) before the heater is even switched on. Returns `true` if it
    /// tripped.
    pub(crate) fn check_before_heating(
        &mut self,
        cfg: &SafetyConfig,
        now: MonoTime,
        wall: EpochMs,
    ) -> bool {
        if self.lock.is_some() {
            return false;
        }
        if let Some((v, at)) = self.last_good {
            if now - at < cfg.ir_stale_after && v > cfg.heater_cutoff_c {
                self.trip(
                    cfg,
                    HeaterLockReason::OverTemperature {
                        ir_c: v,
                        cutoff_c: cfg.heater_cutoff_c,
                    },
                    now,
                    wall,
                );
                return true;
            }
        }
        false
    }

    fn trip(&mut self, cfg: &SafetyConfig, reason: HeaterLockReason, now: MonoTime, wall: EpochMs) {
        while let Some(&t0) = self.trips.front() {
            if now - t0 > cfg.latch_window {
                self.trips.pop_front()
            } else {
                break;
            };
        }
        self.trips.push_back(now);
        let n = self.trips.len() as u32;
        let latched = n >= cfg.latch_trips || self.lock.as_ref().is_some_and(|l| l.latched);
        tracing::warn!(
            ?reason,
            trips_in_window = n,
            latched,
            "thermal interlock tripped: heater off and locked"
        );
        self.heat_on_since = None;
        self.lock = Some(Lock {
            reason,
            since: wall,
            since_mono: now,
            trips_in_window: n,
            latched,
            good_reads: 0,
        });
    }

    /// `Err(HeaterLocked)` while locked.
    pub(crate) fn heater_allowed(&self) -> Result<(), HalError> {
        match &self.lock {
            Some(l) => Err(HalError::HeaterLocked {
                reason: l.reason.clone(),
                latched: l.latched,
            }),
            None => Ok(()),
        }
    }

    pub(crate) fn is_locked(&self) -> bool {
        self.lock.is_some()
    }

    /// Is an IR read due (while heating, or within the window after a trip)?
    pub(crate) fn read_due(
        &self,
        cfg: &SafetyConfig,
        t: &InterlockTuning,
        now: MonoTime,
        heating: bool,
    ) -> bool {
        let wanted = heating
            || self
                .lock
                .as_ref()
                .is_some_and(|l| now - l.since_mono < t.locked_read_window);
        wanted
            && self
                .last_attempt
                .is_none_or(|a| now - a >= cfg.interlock_read_interval)
    }

    pub(crate) fn info(&self) -> Option<HeaterLock> {
        self.lock.as_ref().map(|l| HeaterLock {
            reason: l.reason.clone(),
            since: l.since,
            trips_in_window: l.trips_in_window,
            latched: l.latched,
        })
    }

    /// `HalAdmin::reset_heater_lock`, after a fresh read `r` was fed through
    /// [`on_read`](Self::on_read). Clears a (possibly latched) lock if the
    /// clearing condition holds now; also forgets the trip history (the user
    /// acknowledged the trips).
    pub(crate) fn admin_reset(&mut self, cfg: &SafetyConfig, r: &Reading) -> Result<(), HalError> {
        let Some(l) = &self.lock else {
            self.trips.clear();
            return Ok(());
        };
        let ok = match r {
            Reading::Good(v) => clearing_condition(cfg, l, *v),
            _ => false,
        };
        if ok {
            tracing::info!(reason = ?l.reason, "heater lock reset by admin");
            self.lock = None;
            self.trips.clear();
            Ok(())
        } else {
            Err(HalError::HeaterLocked {
                reason: l.reason.clone(),
                latched: l.latched,
            })
        }
    }
}

fn clearing_condition(cfg: &SafetyConfig, l: &Lock, v: f64) -> bool {
    match l.reason {
        HeaterLockReason::OverTemperature { .. } => {
            v < cfg.heater_cutoff_c - cfg.cutoff_clear_margin_c
        }
        HeaterLockReason::StaleReading { .. } | HeaterLockReason::Implausible { .. } => {
            l.good_reads >= cfg.sensor_fault_clear_reads
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t() -> InterlockTuning {
        InterlockTuning {
            locked_read_window: Duration::from_secs(600),
            jump_reference_age: Duration::from_secs(30),
        }
    }
    fn at(s: f64) -> MonoTime {
        MonoTime::from_nanos((s * 1e9) as u64)
    }
    const W: EpochMs = EpochMs(0);

    #[test]
    fn classification() {
        let c = SafetyConfig::test();
        let mut i = Interlock::default();
        assert_eq!(i.classify(&c, &t(), None, at(0.0)), Reading::Failed);
        assert_eq!(
            i.classify(&c, &t(), Some(1000.0), at(0.0)),
            Reading::Glitch(1000.0)
        );
        assert!(matches!(
            i.classify(&c, &t(), Some(-1.0), at(0.0)),
            Reading::Implausible { .. }
        ));
        assert!(matches!(
            i.classify(&c, &t(), Some(85.0), at(0.0)),
            Reading::Implausible { .. }
        ));
        assert!(matches!(
            i.classify(&c, &t(), Some(f64::NAN), at(0.0)),
            Reading::Implausible { .. }
        ));
        i.on_read(&c, &t(), Some(25.0), at(0.0), W, false);
        assert!(matches!(
            i.classify(&c, &t(), Some(31.0), at(1.0)),
            Reading::Implausible { .. }
        ));
        assert_eq!(
            i.classify(&c, &t(), Some(29.0), at(1.0)),
            Reading::Good(29.0)
        );
        // Reference older than 30 s is not used.
        assert_eq!(
            i.classify(&c, &t(), Some(31.0), at(31.0)),
            Reading::Good(31.0)
        );
    }

    #[test]
    fn over_temperature_trip_and_clear() {
        let c = SafetyConfig::test();
        let mut i = Interlock {
            heat_on_since: Some(at(0.0)),
            ..Default::default()
        };
        assert!(!i.on_read(&c, &t(), Some(35.5), at(0.0), W, true).1);
        assert!(i.on_read(&c, &t(), Some(36.5), at(1.0), W, true).1);
        assert!(i.heater_allowed().is_err());
        // 35 is not below 36 - 2.
        i.on_read(&c, &t(), Some(35.0), at(2.0), W, false);
        assert!(i.is_locked());
        i.on_read(&c, &t(), Some(33.9), at(3.0), W, false);
        assert!(!i.is_locked());
    }

    #[test]
    fn stale_counts_from_later_of_on_and_good() {
        let c = SafetyConfig::test();
        let mut i = Interlock::default();
        i.on_read(&c, &t(), Some(25.0), at(0.0), W, false);
        i.heat_on_since = Some(at(10.0));
        assert!(!i.check_stale(&c, at(15.9), W, true));
        assert!(i.check_stale(&c, at(16.0), W, true));
        assert!(matches!(
            i.info().unwrap().reason,
            HeaterLockReason::StaleReading { .. }
        ));
        // Sensor fault: three consecutive good reads clear; a failure resets.
        i.on_read(&c, &t(), Some(25.0), at(17.0), W, false);
        i.on_read(&c, &t(), None, at(18.0), W, false);
        i.on_read(&c, &t(), Some(25.0), at(19.0), W, false);
        i.on_read(&c, &t(), Some(25.0), at(20.0), W, false);
        assert!(i.is_locked());
        i.on_read(&c, &t(), Some(25.0), at(21.0), W, false);
        assert!(!i.is_locked());
    }

    #[test]
    fn latching_after_three_trips_in_window() {
        let c = SafetyConfig::test();
        let mut i = Interlock::default();
        for k in 0..3 {
            let base = k as f64 * 60.0;
            i.heat_on_since = Some(at(base));
            assert!(i.on_read(&c, &t(), Some(37.0), at(base), W, true).1);
            let l = i.info().unwrap();
            assert_eq!(l.trips_in_window, k + 1);
            assert_eq!(l.latched, k == 2);
            i.on_read(&c, &t(), Some(33.0), at(base + 10.0), W, false);
        }
        assert!(i.is_locked(), "latched lock does not auto-clear");
        let r = i.on_read(&c, &t(), Some(36.5), at(200.0), W, false).0;
        assert!(
            i.admin_reset(&c, &r).is_err(),
            "clearing condition must hold"
        );
        let r = i.on_read(&c, &t(), Some(33.0), at(201.0), W, false).0;
        i.admin_reset(&c, &r).unwrap();
        assert!(!i.is_locked());
    }

    #[test]
    fn trips_outside_window_do_not_latch() {
        let c = SafetyConfig::test();
        let mut i = Interlock::default();
        for k in 0..3 {
            let base = k as f64 * 1000.0; // > 30 min apart overall
            i.on_read(&c, &t(), Some(37.0), at(base), W, true);
            i.on_read(&c, &t(), Some(33.0), at(base + 1.0), W, false);
        }
        assert!(!i.is_locked());
    }

    #[test]
    fn read_due_rules() {
        let c = SafetyConfig::test();
        let mut i = Interlock::default();
        assert!(!i.read_due(&c, &t(), at(0.0), false));
        assert!(i.read_due(&c, &t(), at(0.0), true));
        i.on_read(&c, &t(), Some(25.0), at(0.0), W, true);
        assert!(!i.read_due(&c, &t(), at(1.9), true));
        assert!(i.read_due(&c, &t(), at(2.0), true));
        // Locked: keep reading for 10 min after the trip.
        i.on_read(&c, &t(), Some(40.0), at(2.0), W, true);
        assert!(i.read_due(&c, &t(), at(4.0), false));
        assert!(!i.read_due(&c, &t(), at(603.0), false));
    }

    #[test]
    fn pre_heat_check() {
        let c = SafetyConfig::test();
        let mut i = Interlock::default();
        i.on_read(&c, &t(), Some(36.5), at(0.0), W, false);
        assert!(i.check_before_heating(&c, at(1.0), W));
        assert!(i.heater_allowed().is_err());
    }
}
