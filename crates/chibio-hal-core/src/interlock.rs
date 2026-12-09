//! The thermal interlock of one reactor (docs/SAFETY.md §3) and the legacy IR
//! glitch filter. Pure state machine: no I/O, time passed in.
//!
//! The only trip is over-temperature: `overtemp_reads` consecutive good IR
//! reads above the cut-off while heating. Missing, stale or implausible
//! readings do not trip (the heater PWM runs in hardware; the thermostat
//! script handles sensor faults).

use std::time::Duration;

use chibio_api::hal::HalError;
use chibio_api::safety::{HeaterLock, HeaterLockReason, SafetyConfig, legacy};
use chibio_clock::{EpochMs, MonoTime};

/// Core-side interlock tuning that is not part of `SafetyConfig`.
#[derive(Clone, Debug)]
pub(crate) struct InterlockTuning {
    /// How long after a trip the HAL keeps reading IR on its own (10 min).
    pub locked_read_window: Duration,
    /// The pre-heat check only looks at a good reading younger than this
    /// (30 s).
    pub preheat_read_age: Duration,
}

/// Classification of one IR read attempt (docs/SAFETY.md §3.2).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Reading {
    /// Backend error or a non-finite value.
    Failed,
    /// Raw value above 100 °C: discarded by the legacy filter (a failed read).
    Glitch(f64),
    Good(f64),
}

#[derive(Clone, Debug)]
struct Lock {
    reason: HeaterLockReason,
    since: EpochMs,
    since_mono: MonoTime,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Interlock {
    /// Last IR read attempt (any outcome).
    pub last_attempt: Option<MonoTime>,
    /// Last good read: value and time.
    pub last_good: Option<(f64, MonoTime)>,
    /// Consecutive good reads above the cut-off (reset by a good read at or
    /// below it; failed and glitch reads neither count nor reset).
    high_reads: u32,
    lock: Option<Lock>,
}

impl Interlock {
    /// Classifies a raw reading (`None` = backend error).
    pub(crate) fn classify(&self, raw: Option<f64>) -> Reading {
        match raw {
            None => Reading::Failed,
            Some(v) if !v.is_finite() => Reading::Failed,
            Some(v) if v > legacy::IR_GLITCH_ABOVE_C => Reading::Glitch(v),
            Some(v) => Reading::Good(v),
        }
    }

    /// Feeds one IR read attempt. `heating`: HEAT > 0 right now. Returns the
    /// classification and whether this read tripped the interlock (the
    /// caller must then switch HEAT off).
    pub(crate) fn on_read(
        &mut self,
        cfg: &SafetyConfig,
        raw: Option<f64>,
        now: MonoTime,
        wall: EpochMs,
        heating: bool,
    ) -> (Reading, bool) {
        let r = self.classify(raw);
        self.last_attempt = Some(now);
        let mut tripped = false;
        if let Reading::Good(v) = r {
            self.last_good = Some((v, now));
            if v > cfg.heater_cutoff_c {
                self.high_reads = self.high_reads.saturating_add(1);
            } else {
                self.high_reads = 0;
            }
            if self.lock.is_some() && clearing_condition(cfg, v) {
                tracing::info!(ir_c = v, "heater lock cleared");
                self.lock = None;
            }
            if heating && self.lock.is_none() && self.high_reads >= cfg.overtemp_reads {
                self.trip(cfg, v, now, wall);
                tripped = true;
            }
        }
        (r, tripped)
    }

    /// Pre-heat check: enough consecutive high good reads, the last one
    /// fresh, refuse (and trip) before the heater is even switched on.
    /// Returns `true` if it tripped.
    pub(crate) fn check_before_heating(
        &mut self,
        cfg: &SafetyConfig,
        t: &InterlockTuning,
        now: MonoTime,
        wall: EpochMs,
    ) -> bool {
        if self.lock.is_some() || self.high_reads < cfg.overtemp_reads {
            return false;
        }
        match self.last_good {
            Some((v, at)) if now - at < t.preheat_read_age && v > cfg.heater_cutoff_c => {
                self.trip(cfg, v, now, wall);
                true
            }
            _ => false,
        }
    }

    fn trip(&mut self, cfg: &SafetyConfig, ir_c: f64, now: MonoTime, wall: EpochMs) {
        let reason = HeaterLockReason::OverTemperature {
            ir_c,
            cutoff_c: cfg.heater_cutoff_c,
        };
        tracing::warn!(?reason, "thermal interlock tripped: heater off and locked");
        self.lock = Some(Lock {
            reason,
            since: wall,
            since_mono: now,
        });
    }

    /// `Err(HeaterLocked)` while locked.
    pub(crate) fn heater_allowed(&self) -> Result<(), HalError> {
        match &self.lock {
            Some(l) => Err(HalError::HeaterLocked {
                reason: l.reason.clone(),
                latched: false,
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
            latched: false,
        })
    }

    /// `HalAdmin::reset_heater_lock`, after a fresh read `r` was fed through
    /// [`on_read`](Self::on_read) (which already cleared the lock if the
    /// clearing condition held). Fails with `HeaterLocked` if the lock is
    /// still there.
    pub(crate) fn admin_reset(&mut self, cfg: &SafetyConfig, r: &Reading) -> Result<(), HalError> {
        let Some(l) = &self.lock else {
            return Ok(());
        };
        if matches!(r, Reading::Good(v) if clearing_condition(cfg, *v)) {
            tracing::info!(reason = ?l.reason, "heater lock reset by admin");
            self.lock = None;
            Ok(())
        } else {
            self.heater_allowed()
        }
    }
}

fn clearing_condition(cfg: &SafetyConfig, v: f64) -> bool {
    v < cfg.heater_cutoff_c - cfg.cutoff_clear_margin_c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t() -> InterlockTuning {
        InterlockTuning {
            locked_read_window: Duration::from_secs(600),
            preheat_read_age: Duration::from_secs(30),
        }
    }
    fn at(s: f64) -> MonoTime {
        MonoTime::from_nanos((s * 1e9) as u64)
    }
    const W: EpochMs = EpochMs(0);

    #[test]
    fn classification() {
        let i = Interlock::default();
        assert_eq!(i.classify(None), Reading::Failed);
        assert_eq!(i.classify(Some(f64::NAN)), Reading::Failed);
        assert_eq!(i.classify(Some(1000.0)), Reading::Glitch(1000.0));
        assert_eq!(i.classify(Some(-40.0)), Reading::Good(-40.0));
        assert_eq!(i.classify(Some(85.0)), Reading::Good(85.0));
    }

    #[test]
    fn three_in_a_row_trip_and_clear() {
        let c = SafetyConfig::test();
        let mut i = Interlock::default();
        assert!(!i.on_read(&c, Some(36.5), at(0.0), W, true).1);
        assert!(!i.on_read(&c, Some(36.5), at(2.0), W, true).1);
        assert!(i.on_read(&c, Some(36.5), at(4.0), W, true).1);
        assert!(i.heater_allowed().is_err());
        // 35 is not below 36 - 2.
        i.on_read(&c, Some(35.0), at(5.0), W, false);
        assert!(i.is_locked());
        i.on_read(&c, Some(33.9), at(6.0), W, false);
        assert!(!i.is_locked());
    }

    #[test]
    fn no_trip_without_good_reads_for_a_long_time() {
        let c = SafetyConfig::test();
        let mut i = Interlock::default();
        i.on_read(&c, Some(25.0), at(0.0), W, true);
        for k in 1..=30 {
            let (r, tripped) = i.on_read(&c, None, at(2.0 * k as f64), W, true);
            assert_eq!((r, tripped), (Reading::Failed, false));
        }
        assert!(!i.is_locked() && i.heater_allowed().is_ok());
    }

    #[test]
    fn reset_and_non_counting_reads() {
        let c = SafetyConfig::test();
        let mut i = Interlock::default();
        i.on_read(&c, Some(37.0), at(0.0), W, true);
        i.on_read(&c, Some(37.0), at(2.0), W, true);
        // Failed and glitch reads neither count nor reset.
        assert!(!i.on_read(&c, None, at(4.0), W, true).1);
        assert!(!i.on_read(&c, Some(500.0), at(6.0), W, true).1);
        assert!(i.on_read(&c, Some(37.0), at(8.0), W, true).1);
        // A read at or below the cut-off resets.
        let mut i = Interlock::default();
        i.on_read(&c, Some(37.0), at(0.0), W, true);
        i.on_read(&c, Some(37.0), at(2.0), W, true);
        i.on_read(&c, Some(36.0), at(4.0), W, true);
        assert!(!i.on_read(&c, Some(37.0), at(6.0), W, true).1);
        assert!(!i.on_read(&c, Some(37.0), at(8.0), W, true).1);
        assert!(i.on_read(&c, Some(37.0), at(10.0), W, true).1);
    }

    #[test]
    fn no_latch_after_many_trips() {
        let c = SafetyConfig::test();
        let mut i = Interlock::default();
        for k in 0..6 {
            let base = k as f64 * 60.0;
            for j in 0..3 {
                i.on_read(&c, Some(37.0), at(base + j as f64), W, true);
            }
            assert!(i.is_locked());
            assert!(!i.info().unwrap().latched);
            i.on_read(&c, Some(33.0), at(base + 10.0), W, false);
            assert!(!i.is_locked(), "trip {k} clears by itself");
        }
    }

    #[test]
    fn admin_reset() {
        let c = SafetyConfig::test();
        let mut i = Interlock::default();
        for j in 0..3 {
            i.on_read(&c, Some(37.0), at(j as f64), W, true);
        }
        let r = i.on_read(&c, Some(36.5), at(10.0), W, false).0;
        assert!(i.admin_reset(&c, &r).is_err());
        assert!(i.is_locked());
        let r = i.on_read(&c, Some(33.0), at(11.0), W, false).0;
        i.admin_reset(&c, &r).unwrap();
        assert!(!i.is_locked());
        i.admin_reset(&c, &Reading::Failed).unwrap();
    }

    #[test]
    fn read_due_rules() {
        let c = SafetyConfig::test();
        let mut i = Interlock::default();
        assert!(!i.read_due(&c, &t(), at(0.0), false));
        assert!(i.read_due(&c, &t(), at(0.0), true));
        i.on_read(&c, Some(25.0), at(0.0), W, true);
        assert!(!i.read_due(&c, &t(), at(1.9), true));
        assert!(i.read_due(&c, &t(), at(2.0), true));
        // Locked: keep reading for 10 min after the trip.
        for k in 0..3 {
            i.on_read(&c, Some(40.0), at(2.0 + k as f64), W, true);
        }
        assert!(i.is_locked());
        assert!(i.read_due(&c, &t(), at(6.0), false));
        assert!(!i.read_due(&c, &t(), at(700.0), false));
    }

    #[test]
    fn pre_heat_check() {
        let c = SafetyConfig::test();
        let mut i = Interlock::default();
        i.on_read(&c, Some(36.5), at(0.0), W, false);
        i.on_read(&c, Some(36.5), at(1.0), W, false);
        assert!(!i.check_before_heating(&c, &t(), at(2.0), W));
        i.on_read(&c, Some(36.5), at(2.0), W, false);
        assert!(!i.check_before_heating(&c, &t(), at(40.0), W), "stale");
        assert!(i.check_before_heating(&c, &t(), at(3.0), W));
        assert!(i.heater_allowed().is_err());
    }
}
