//! The measurements of one reactor (docs/controlscripts.md, "Measurements"):
//! `measure_spectrum`, `measure_od_raw(n)` (the raw laser reading; the OD
//! formula lives in the scripts and in [`od_from_raw`]), `measure_fp`. Plain
//! Rust, no Rhai: the script runtime's measurement threads and the manual
//! measurements call them.
//!
//! All of them are atomic HAL `measure_spectrum` calls: they need no lease and
//! never see another owner's lights (`exclusive_optics` whenever they supply
//! illumination). `measure_od_raw` waits 0.25 s between readings **on the
//! [`Clock`]** (so virtual time works). They block the calling thread only.
//!
//! Decisions:
//! * `measure_spectrum` without illumination does *not* set `exclusive_optics`
//!   (it measures whatever light is on); with illumination it always does.
//! * `measure_od_raw` returns the mean raw count (and sets `hw.od.raw`); it
//!   applies no zero (docs/controlscripts.md, "od_calibration"). `measure_od_readings` returns
//!   the single readings (the cycle averages the per-reading ODs, as legacy).
//! * `measure_fp` defaults to LED level 0.1 (legacy), 255 steps.

use std::sync::Arc;
use std::time::Duration;

use chibio_api::hal::{HalError, HalResult, OutputLevel, Reactor, Spectrum, SpectrumRequest};
use chibio_api::ids::{Band, Output};
use chibio_api::vars::Value;
use chibio_clock::{Clock, Signal};

use crate::store::{Store, Writer};

/// Laser level used for OD readings.
pub const OD_LASER_LEVEL: f64 = 0.5;
/// Gain of OD readings.
pub const OD_GAIN: u8 = 1;
/// Integration steps of OD and FP readings (legacy).
pub const MEASURE_STEPS: u8 = 255;
/// Pause between the readings of one `measure_od(n)`.
pub const OD_READING_PAUSE: Duration = Duration::from_millis(250);
/// Default FP LED level (legacy).
pub const FP_DEFAULT_LEVEL: f64 = 0.1;

/// Result of [`Measure::measure_fp`].
#[derive(Clone, Debug, PartialEq)]
pub struct FpMeasurement {
    pub base: f64,
    /// `emit / base` for each emission band (raw counts if `base == 0`).
    pub emit: Vec<f64>,
}

/// Legacy OD formula: `r = log10(zero / raw)`, `od = b·r + a·r²`; `raw ≤
/// 0.001` → 0.
pub fn od_from_raw(raw: f64, zero: f64, a: f64, b: f64) -> f64 {
    if raw.abs() > 0.001 {
        let r = (zero / raw).log10();
        b * r + a * r * r
    } else {
        0.0
    }
}

/// The measurement functions of one reactor.
pub struct Measure {
    reactor: Arc<dyn Reactor>,
    store: Arc<Store>,
    clock: Arc<dyn Clock>,
    epoch_observer: Option<Arc<dyn Fn(u64) + Send + Sync>>,
}

impl Measure {
    pub fn new(reactor: Arc<dyn Reactor>, store: Arc<Store>, clock: Arc<dyn Clock>) -> Self {
        Measure {
            reactor,
            store,
            clock,
            epoch_observer: None,
        }
    }

    /// Reports the `boot_epoch` of every spectrum to `f` (typically
    /// `RawAdapters::observe_boot_epoch`, so a power loss seen by a
    /// measurement triggers the re-apply).
    pub fn with_epoch_observer(mut self, f: Arc<dyn Fn(u64) + Send + Sync>) -> Self {
        self.epoch_observer = Some(f);
        self
    }

    /// `measure_spectrum(bands, gain, steps[, illumination])`.
    pub fn measure_spectrum(
        &self,
        bands: &[Band],
        gain: u8,
        steps: u8,
        illumination: &[OutputLevel],
    ) -> HalResult<Spectrum> {
        let req = SpectrumRequest {
            bands: bands.to_vec(),
            gain,
            steps,
            illumination: illumination.to_vec(),
            exclusive_optics: !illumination.is_empty(),
        };
        let s = self.reactor.measure_spectrum(&req)?;
        if let Some(f) = &self.epoch_observer {
            f(s.boot_epoch);
        }
        Ok(s)
    }

    /// `measure_od_readings(n)`, `1 ≤ n ≤ 16`: the raw `CLEAR` counts of `n`
    /// laser readings in order (legacy protocol: laser 0.5, gain 1, 255
    /// steps, 0.25 s apart). Sets `hw.od.raw` to their mean; applies no zero.
    /// (Legacy converts each reading to an OD and averages the ODs, so the
    /// callers that want an OD need the single readings.) Once `cancel` is
    /// raised no further reading is taken: an error.
    pub fn measure_od_readings(&self, n: u32, cancel: Option<&Signal>) -> HalResult<Vec<f64>> {
        if !(1..=16).contains(&n) {
            return Err(HalError::invalid(format!(
                "measure_od_raw: n = {n} not in 1..=16"
            )));
        }
        let illum = [OutputLevel::new(Output::Laser650, OD_LASER_LEVEL)];
        let mut readings = Vec::with_capacity(n as usize);
        for i in 0..n {
            if i > 0 {
                self.clock.wait_until(Some(self.clock.now() + OD_READING_PAUSE), cancel);
            }
            if cancel.is_some_and(Signal::is_raised) {
                return Err(HalError::invalid("the measurement was cancelled"));
            }
            let s = self.measure_spectrum(&[Band::Clear], OD_GAIN, MEASURE_STEPS, &illum)?;
            readings.push(f64::from(s.get(Band::Clear).unwrap_or(0)));
        }
        let raw = readings.iter().sum::<f64>() / f64::from(n);
        let _ = self
            .store
            .write("hw.od.raw", Value::Float(raw), Writer::Runtime);
        Ok(readings)
    }

    /// `measure_od_raw(n)`: the mean of [`Self::measure_od_readings`].
    pub fn measure_od_raw(&self, n: u32) -> HalResult<f64> {
        let r = self.measure_od_readings(n, None)?;
        Ok(r.iter().sum::<f64>() / r.len() as f64)
    }

    /// `measure_fp(led, bands, gain[, level])`: `bands` = `[base, emit1,
    /// emit2]` (1–3 bands).
    pub fn measure_fp(
        &self,
        led: Output,
        bands: &[Band],
        gain: u8,
        level: Option<f64>,
    ) -> HalResult<FpMeasurement> {
        if !led.is_illumination() {
            return Err(HalError::invalid(format!(
                "measure_fp: {led} is not an illumination output"
            )));
        }
        if bands.is_empty() || bands.len() > 3 {
            return Err(HalError::invalid(
                "measure_fp: 1 to 3 bands (base, emit1, emit2)",
            ));
        }
        let level = level.unwrap_or(FP_DEFAULT_LEVEL);
        if !(0.0..=1.0).contains(&level) {
            return Err(HalError::invalid(format!(
                "measure_fp: level {level} not in [0, 1]"
            )));
        }
        let s =
            self.measure_spectrum(bands, gain, MEASURE_STEPS, &[OutputLevel::new(led, level)])?;
        let counts: Vec<f64> = bands
            .iter()
            .map(|b| f64::from(s.get(*b).unwrap_or(0)))
            .collect();
        let base = counts[0];
        let emit = counts[1..]
            .iter()
            .map(|e| if base > 0.0 { e / base } else { *e })
            .collect();
        Ok(FpMeasurement { base, emit })
    }
}
