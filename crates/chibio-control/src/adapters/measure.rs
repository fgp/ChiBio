//! Measurement helper functions (REFACTORING.md §5.4.2; docs/SCRIPTING.md §5):
//! `measure_spectrum`, `measure_od(n)` with the legacy OD calibration math,
//! `measure_fp`, and the OD calibration action. Plain Rust, no Rhai: the
//! script runtime (WP 3.1) wraps them.
//!
//! All of them are atomic HAL `measure_spectrum` calls: they need no lease and
//! never see another owner's lights (`exclusive_optics` whenever they supply
//! illumination). `measure_od` waits 0.25 s between readings **on the
//! [`Clock`]** (so virtual time works). They block the calling thread only.
//!
//! Decisions:
//! * `measure_spectrum` without illumination does *not* set `exclusive_optics`
//!   (it measures whatever light is on); with illumination it always does.
//! * `measure_od` averages the per-reading ODs (each computed from its own
//!   raw count); `od.raw` is set to the mean raw count.
//! * `measure_fp` defaults to LED level 0.1 (legacy), 255 steps.

use std::sync::Arc;
use std::time::Duration;

use chibio_api::control::{CalibrateOd, ControlError, ControlResult, OdCalibration};
use chibio_api::hal::{HalError, HalResult, OutputLevel, Reactor, Spectrum, SpectrumRequest};
use chibio_api::ids::{Band, Output};
use chibio_api::vars::Value;
use chibio_clock::Clock;

use super::vars::OD_ZERO_RANGE;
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
/// Readings used when calibrating without a given raw value.
pub const CALIBRATION_READINGS: u32 = 4;

/// Result of [`Measure::measure_od`].
#[derive(Clone, Debug, PartialEq)]
pub struct OdMeasurement {
    /// Mean calibrated OD.
    pub od: f64,
    /// Mean raw `CLEAR` count.
    pub raw: f64,
}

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

/// Legacy `CalibrateOD` (laser): the `od.zero` for which `raw` reads as
/// `actual_od` (inverse of the quadratic), clamped to the legacy limits.
pub fn od_zero_from_calibration(raw: f64, actual_od: f64, a: f64, b: f64) -> f64 {
    let actual = actual_od.max(0.0);
    let r = (actual / a + (b / (2.0 * a)).powi(2)).sqrt() - b / (2.0 * a);
    ((10.0_f64).powf(r) * raw).clamp(OD_ZERO_RANGE.0, OD_ZERO_RANGE.1)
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

    /// `measure_od(n)`, `1 ≤ n ≤ 16`.
    pub fn measure_od(&self, n: u32) -> HalResult<OdMeasurement> {
        if !(1..=16).contains(&n) {
            return Err(HalError::invalid(format!(
                "measure_od: n = {n} not in 1..=16"
            )));
        }
        let (zero, a, b) = {
            let v = self
                .store
                .get_many(&["od.zero", "od.cal_a", "od.cal_b"])
                .map_err(|e| HalError::Internal {
                    message: e.to_string(),
                })?;
            let f = |x: &Value| x.as_f64().unwrap_or(0.0);
            (f(&v[0]), f(&v[1]), f(&v[2]))
        };
        let illum = [OutputLevel::new(Output::Laser650, OD_LASER_LEVEL)];
        let (mut od_sum, mut raw_sum) = (0.0, 0.0);
        for i in 0..n {
            if i > 0 {
                self.clock.sleep(OD_READING_PAUSE);
            }
            let s = self.measure_spectrum(&[Band::Clear], OD_GAIN, MEASURE_STEPS, &illum)?;
            let raw = f64::from(s.get(Band::Clear).unwrap_or(0));
            raw_sum += raw;
            od_sum += od_from_raw(raw, zero, a, b);
        }
        let raw = raw_sum / f64::from(n);
        let _ = self
            .store
            .write("od.raw", Value::Float(raw), Writer::Runtime);
        Ok(OdMeasurement {
            od: od_sum / f64::from(n),
            raw,
        })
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

    /// The OD calibration action (legacy `CalibrateOD`): sets `od.zero` (a
    /// persisted calibration variable) so that `raw` reads as `actual_od`.
    /// Without `raw`, measures [`CALIBRATION_READINGS`] readings now.
    pub fn calibrate_od(&self, req: &CalibrateOd) -> ControlResult<OdCalibration> {
        if !req.actual_od.is_finite() || req.actual_od < 0.0 {
            return Err(ControlError::InvalidArgument {
                message: format!("actual_od {} must be finite and >= 0", req.actual_od),
            });
        }
        let raw = match req.raw {
            Some(r) if r.is_finite() => r,
            Some(r) => {
                return Err(ControlError::InvalidArgument {
                    message: format!("raw {r} is not finite"),
                });
            }
            None => self.measure_od(CALIBRATION_READINGS)?.raw,
        };
        let a = self.store.get_f64("od.cal_a").unwrap_or(0.0);
        let b = self.store.get_f64("od.cal_b").unwrap_or(0.0);
        if a <= 0.0 {
            return Err(ControlError::InvalidArgument {
                message: "od.cal_a must be > 0 for calibration".into(),
            });
        }
        let zero = od_zero_from_calibration(raw, req.actual_od, a, b);
        self.store
            .write("od.zero", Value::Float(zero), Writer::Runtime)?;
        Ok(OdCalibration { raw, od_zero: zero })
    }
}
