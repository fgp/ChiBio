//! Hardware-protection configuration: thermal interlock, actuator envelope,
//! lease/TTL caps (REFACTORING.md §5.2.3, §5.2.3a; docs/SAFETY.md).
//!
//! The HAL (`chibio-hal-core`, shared by the real hardware and the simulator)
//! enforces these values below every script and process. The variable store
//! enforces the setpoint range for variables with
//! [`crate::vars::VarRole::TemperatureSetpoint`].
//!
//! **The default is the [`SafetyProfile::Test`] profile** (35 °C cap, 36 °C
//! cut-off). Only the production configuration installed at cutover (WP 6.2)
//! selects [`SafetyProfile::Production`].
//!
//! A configuration can only be *tighter* than the hard limits in
//! [`hard_limits`]; [`SafetyConfig::validate`] enforces that, and the HAL
//! refuses to start with an invalid configuration.

use std::time::Duration;

use chibio_clock::EpochMs;
use serde::{Deserialize, Serialize};

use crate::serde_util::{opt_secs, secs};

/// Values fixed by the legacy software. They are **not configurable** through
/// any API or config file; changing them means changing code, with review.
pub mod legacy {
    use std::time::Duration;

    /// Reactor PCA9685 (`0x60`) prescale: `0x03` ≈ 1526 Hz.
    pub const REACTOR_PWM_PRESCALE: u8 = 0x03;
    /// Pump-board PCA9685 (`0x61`) prescale: `0x1e` ≈ 200 Hz.
    pub const PUMP_PWM_PRESCALE: u8 = 0x1e;
    /// Laser DAC scaling: DAC code = `int(level * LASER_DAC_SCALE * 4095.9)`.
    pub const LASER_DAC_SCALE: f64 = 0.303;
    /// Stirrer spin-up: first step, always.
    pub const STIR_KICK_LEVEL: f64 = 1.0;
    /// Duration of the first spin-up step.
    pub const STIR_KICK: Duration = Duration::from_millis(1500);
    /// Second step (only if target > [`STIR_STEP2_IF_ABOVE`]).
    pub const STIR_STEP2_LEVEL: f64 = 0.5;
    /// Threshold for the second step.
    pub const STIR_STEP2_IF_ABOVE: f64 = 0.4;
    /// Third step (only if target > [`STIR_STEP3_IF_ABOVE`]).
    pub const STIR_STEP3_LEVEL: f64 = 0.7;
    /// Threshold for the third step.
    pub const STIR_STEP3_IF_ABOVE: f64 = 0.8;
    /// Duration of the second and third steps.
    pub const STIR_STEP: Duration = Duration::from_millis(750);
    /// The legacy default stirring level (use this in tests).
    pub const STIR_DEFAULT_LEVEL: f64 = 0.5;
    /// Legacy IR glitch filter: readings above this are discarded (the
    /// MLX90614 sometimes returns ~1000 °C on a bad read).
    pub const IR_GLITCH_ABOVE_C: f64 = 100.0;
    /// Watchdog pin (P8_11) high time.
    pub const WATCHDOG_HIGH: Duration = Duration::from_millis(50);
    /// Watchdog pin low time (period ≈ 200 ms).
    pub const WATCHDOG_LOW: Duration = Duration::from_millis(150);
    /// Wait after starting the watchdog before touching any reactor.
    pub const WATCHDOG_BOOT_WAIT: Duration = Duration::from_secs(2);
}

/// The stirrer spin-up sequence for starting at `target` from standstill
/// (legacy `SetOutput('Stir')`): the list of `(level, hold time)` steps to
/// apply *before* setting `target`. Empty for `target <= 0`.
///
/// ```
/// # use chibio_api::safety::stir_spinup;
/// # use std::time::Duration;
/// let s = stir_spinup(0.5);
/// assert_eq!(s, vec![(1.0, Duration::from_millis(1500)), (0.5, Duration::from_millis(750))]);
/// ```
pub fn stir_spinup(target: f64) -> Vec<(f64, Duration)> {
    use legacy::*;
    let mut v = Vec::new();
    if target > 0.0 {
        v.push((STIR_KICK_LEVEL, STIR_KICK));
        if target > STIR_STEP2_IF_ABOVE {
            v.push((STIR_STEP2_LEVEL, STIR_STEP));
        }
        if target > STIR_STEP3_IF_ABOVE {
            v.push((STIR_STEP3_LEVEL, STIR_STEP));
        }
    }
    v
}

/// Absolute limits that no configuration may exceed (the legacy-derived
/// envelope). [`SafetyConfig::validate`] checks every field against these.
pub mod hard_limits {
    use std::time::Duration;
    /// Highest permissible setpoint cap (legacy thermostat max).
    pub const MAX_SETPOINT_C: f64 = 50.0;
    /// Highest permissible cut-off (cap + 2 °C).
    pub const MAX_CUTOFF_C: f64 = 52.0;
    /// The cut-off is at most this far above the cap.
    pub const MAX_CUTOFF_MARGIN_C: f64 = 2.0;
    /// Test profile: highest cap.
    pub const TEST_MAX_SETPOINT_C: f64 = 35.0;
    /// Test profile: highest cut-off.
    pub const TEST_MAX_CUTOFF_C: f64 = 36.0;
    /// Longest interlock read interval.
    pub const MAX_INTERLOCK_INTERVAL: Duration = Duration::from_secs(2);
    /// Longest heater / UV TTL.
    pub const MAX_TTL: Duration = Duration::from_secs(120);
    /// Longest single pump run.
    pub const MAX_PUMP_RUN: Duration = Duration::from_secs(300);
    /// Longest single `pulse` (LED / UV / laser on for a duration).
    pub const MAX_PULSE: Duration = Duration::from_secs(86_400);
    /// Longest lease.
    pub const MAX_LEASE: Duration = Duration::from_secs(120);
}

/// Which safety profile is active. Reported in `HalHealth::safety`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SafetyProfile {
    /// Legacy ranges: setpoints 0–50 °C, cut-off 52 °C. Only for the
    /// production configuration installed at cutover, and only exercised above
    /// 35 °C with the user present.
    Production,
    /// Mandatory during the implementation: cap 35 °C, cut-off 36 °C, heater
    /// TTL ≤ 30 s. **The default.**
    #[default]
    Test,
}

/// The HAL's protective envelope. Serialised as the `[safety]` table of the
/// HAL config file (durations in seconds, as floats).
///
/// Construct with [`SafetyConfig::test`] (= `Default`) or
/// [`SafetyConfig::production`], optionally tighten fields, then
/// [`validate`](SafetyConfig::validate).
///
/// **Deserialisation** starts from the defaults of the given `profile`
/// (default: `test`) and applies only the fields present, then validates; an
/// invalid configuration fails to deserialise. So `[safety]` with just
/// `profile = "production"` yields [`SafetyConfig::production`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "SafetyConfigFile")]
pub struct SafetyConfig {
    /// The active profile.
    pub profile: SafetyProfile,

    // ---- thermal interlock (§5.2.3a) ----
    /// Lowest temperature setpoint (°C) the variable store accepts for
    /// `role = temperature_setpoint` variables. Production/test: 0.
    pub min_setpoint_c: f64,
    /// Highest setpoint (°C), the "cap". Production 50, test 35.
    pub max_setpoint_c: f64,
    /// Hard heater cut-off (°C): IR above this switches the heater off and
    /// locks it. Production 52, test 36.
    pub heater_cutoff_c: f64,
    /// After an over-temperature trip, the lock clears once fresh IR readings
    /// are below `heater_cutoff_c - cutoff_clear_margin_c`. Default 2.
    pub cutoff_clear_margin_c: f64,
    /// While `HEAT > 0`, the IR temperature is read at least this often,
    /// independently of any script. Default 2 s.
    #[serde(with = "secs")]
    pub interlock_read_interval: Duration,
    /// Over-temperature trips only after this many consecutive good IR reads
    /// above `heater_cutoff_c` (failed / glitch reads neither count nor
    /// reset; a good read at or below the cut-off resets). Default 3, >= 1.
    pub overtemp_reads: u32,
    /// Highest heater duty the HAL accepts (`set_outputs(HEAT, x)` with
    /// `x > max_heater_duty` → `InvalidArgument`). Default 1.0 (legacy).
    pub max_heater_duty: f64,

    // ---- actuator envelope ----
    /// Highest stirrer level accepted. Default 1.0 (legacy max).
    pub max_stir: f64,
    /// Longest `run_pump` duration. Default 300 s.
    #[serde(with = "secs")]
    pub max_pump_run: Duration,
    /// Longest `pulse` duration (LED / UV / laser on for a set time, off by
    /// the HAL's timer). Default 3600 s, hard limit 86 400 s.
    #[serde(with = "secs")]
    pub max_pulse: Duration,
    /// Longest TTL for `HEAT > 0` (mandatory). Production 120 s, test 30 s.
    #[serde(with = "secs")]
    pub max_heat_ttl: Duration,
    /// Longest TTL for `UV > 0` (mandatory). Default 120 s.
    #[serde(with = "secs")]
    pub max_uv_ttl: Duration,

    // ---- leases (§5.2.3) ----
    /// Recommended lease duration; clients renew at a third of it. 30 s.
    #[serde(with = "secs")]
    pub default_lease: Duration,
    /// Shortest lease accepted. 1 s.
    #[serde(with = "secs")]
    pub min_lease: Duration,
    /// Longest lease accepted. 120 s.
    #[serde(with = "secs")]
    pub max_lease: Duration,

    // ---- bus-jam escalation (docs/SAFETY.md §6.5) ----
    /// How long the watchdog stops toggling for a **controlled power cycle**
    /// of all reactors (when a jammed reactor may still be heating and the
    /// emergency off failed). The reactors' trip time is not known exactly
    /// (legacy assumed < 1 s). Default 3 s; allowed (0, 30 s].
    #[serde(with = "secs")]
    pub powercycle_off_s: Duration,
}

impl SafetyConfig {
    /// The test profile (the default): cap 35 °C, cut-off 36 °C, heater TTL
    /// ≤ 30 s; everything else as production.
    pub fn test() -> Self {
        SafetyConfig {
            profile: SafetyProfile::Test,
            max_setpoint_c: hard_limits::TEST_MAX_SETPOINT_C,
            heater_cutoff_c: hard_limits::TEST_MAX_CUTOFF_C,
            max_heat_ttl: Duration::from_secs(30),
            ..Self::production()
        }
    }

    /// The production profile: the legacy ranges.
    pub fn production() -> Self {
        SafetyConfig {
            profile: SafetyProfile::Production,
            min_setpoint_c: 0.0,
            max_setpoint_c: 50.0,
            heater_cutoff_c: 52.0,
            cutoff_clear_margin_c: 2.0,
            interlock_read_interval: Duration::from_secs(2),
            overtemp_reads: 3,
            max_heater_duty: 1.0,
            max_stir: 1.0,
            max_pump_run: Duration::from_secs(300),
            max_pulse: Duration::from_secs(3600),
            max_heat_ttl: Duration::from_secs(120),
            max_uv_ttl: Duration::from_secs(120),
            default_lease: Duration::from_secs(30),
            min_lease: Duration::from_secs(1),
            max_lease: Duration::from_secs(120),
            powercycle_off_s: Duration::from_secs(3),
        }
    }

    /// The defaults of `profile`.
    pub fn for_profile(profile: SafetyProfile) -> Self {
        match profile {
            SafetyProfile::Production => Self::production(),
            SafetyProfile::Test => Self::test(),
        }
    }

    /// Checks the configuration against [`hard_limits`] and internal
    /// consistency. Returns every violation found.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        use hard_limits as h;
        let mut e = Vec::new();
        let mut check = |ok: bool, msg: String| {
            if !ok {
                e.push(msg)
            }
        };
        let finite = [
            self.min_setpoint_c,
            self.max_setpoint_c,
            self.heater_cutoff_c,
            self.cutoff_clear_margin_c,
            self.max_heater_duty,
            self.max_stir,
        ];
        check(finite.iter().all(|x| x.is_finite()), "all numeric values must be finite".into());
        check(self.min_setpoint_c >= 0.0, format!("min_setpoint_c {} < 0", self.min_setpoint_c));
        check(self.min_setpoint_c < self.max_setpoint_c, "min_setpoint_c must be < max_setpoint_c".into());
        check(
            self.max_setpoint_c <= h::MAX_SETPOINT_C,
            format!("max_setpoint_c {} > {}", self.max_setpoint_c, h::MAX_SETPOINT_C),
        );
        check(
            self.heater_cutoff_c > self.max_setpoint_c
                && self.heater_cutoff_c <= self.max_setpoint_c + h::MAX_CUTOFF_MARGIN_C
                && self.heater_cutoff_c <= h::MAX_CUTOFF_C,
            format!(
                "heater_cutoff_c {} must be in ({}, {}]",
                self.heater_cutoff_c,
                self.max_setpoint_c,
                (self.max_setpoint_c + h::MAX_CUTOFF_MARGIN_C).min(h::MAX_CUTOFF_C)
            ),
        );
        if self.profile == SafetyProfile::Test {
            check(
                self.max_setpoint_c <= h::TEST_MAX_SETPOINT_C && self.heater_cutoff_c <= h::TEST_MAX_CUTOFF_C,
                "test profile: max_setpoint_c <= 35 and heater_cutoff_c <= 36".into(),
            );
        }
        check(self.cutoff_clear_margin_c > 0.0, "cutoff_clear_margin_c must be > 0".into());
        check(
            self.interlock_read_interval > Duration::ZERO && self.interlock_read_interval <= h::MAX_INTERLOCK_INTERVAL,
            "interlock_read_interval must be in (0, 2 s]".into(),
        );
        check(self.overtemp_reads >= 1, "overtemp_reads must be >= 1".into());
        check(
            self.max_heater_duty > 0.0 && self.max_heater_duty <= 1.0,
            "max_heater_duty must be in (0, 1]".into(),
        );
        check(self.max_stir > 0.0 && self.max_stir <= 1.0, "max_stir must be in (0, 1]".into());
        check(
            self.max_pump_run > Duration::ZERO && self.max_pump_run <= h::MAX_PUMP_RUN,
            "max_pump_run must be in (0, 300 s]".into(),
        );
        check(
            self.max_pulse > Duration::ZERO && self.max_pulse <= h::MAX_PULSE,
            "max_pulse must be in (0, 86400 s]".into(),
        );
        check(
            self.max_heat_ttl > Duration::ZERO && self.max_heat_ttl <= h::MAX_TTL,
            "max_heat_ttl must be in (0, 120 s]".into(),
        );
        if self.profile == SafetyProfile::Test {
            check(self.max_heat_ttl <= Duration::from_secs(30), "test profile: max_heat_ttl <= 30 s".into());
        }
        check(
            self.max_uv_ttl > Duration::ZERO && self.max_uv_ttl <= h::MAX_TTL,
            "max_uv_ttl must be in (0, 120 s]".into(),
        );
        check(
            self.min_lease > Duration::ZERO
                && self.min_lease <= self.default_lease
                && self.default_lease <= self.max_lease
                && self.max_lease <= h::MAX_LEASE,
            "need 0 < min_lease <= default_lease <= max_lease <= 120 s".into(),
        );
        check(
            self.powercycle_off_s > Duration::ZERO && self.powercycle_off_s <= Duration::from_secs(30),
            "powercycle_off_s must be in (0, 30 s]".into(),
        );
        if e.is_empty() { Ok(()) } else { Err(e) }
    }
}

impl Default for SafetyConfig {
    /// The **test** profile.
    fn default() -> Self {
        Self::test()
    }
}

/// On-disk form of [`SafetyConfig`]: every field optional, applied on top of
/// the profile's defaults.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SafetyConfigFile {
    #[serde(default)]
    profile: Option<SafetyProfile>,
    min_setpoint_c: Option<f64>,
    max_setpoint_c: Option<f64>,
    heater_cutoff_c: Option<f64>,
    cutoff_clear_margin_c: Option<f64>,
    #[serde(default, with = "opt_secs")]
    interlock_read_interval: Option<Duration>,
    overtemp_reads: Option<u32>,
    max_heater_duty: Option<f64>,
    max_stir: Option<f64>,
    #[serde(default, with = "opt_secs")]
    max_pump_run: Option<Duration>,
    #[serde(default, with = "opt_secs")]
    max_pulse: Option<Duration>,
    #[serde(default, with = "opt_secs")]
    max_heat_ttl: Option<Duration>,
    #[serde(default, with = "opt_secs")]
    max_uv_ttl: Option<Duration>,
    #[serde(default, with = "opt_secs")]
    default_lease: Option<Duration>,
    #[serde(default, with = "opt_secs")]
    min_lease: Option<Duration>,
    #[serde(default, with = "opt_secs")]
    max_lease: Option<Duration>,
    #[serde(default, with = "opt_secs")]
    powercycle_off_s: Option<Duration>,
}

impl TryFrom<SafetyConfigFile> for SafetyConfig {
    type Error = String;
    fn try_from(f: SafetyConfigFile) -> Result<Self, String> {
        let mut c = SafetyConfig::for_profile(f.profile.unwrap_or_default());
        macro_rules! apply {
            ($($field:ident),*) => { $( if let Some(v) = f.$field { c.$field = v; } )* };
        }
        apply!(
            min_setpoint_c,
            max_setpoint_c,
            heater_cutoff_c,
            cutoff_clear_margin_c,
            interlock_read_interval,
            overtemp_reads,
            max_heater_duty,
            max_stir,
            max_pump_run,
            max_pulse,
            max_heat_ttl,
            max_uv_ttl,
            default_lease,
            min_lease,
            max_lease,
            powercycle_off_s
        );
        c.validate().map_err(|e| format!("invalid safety config: {}", e.join("; ")))?;
        Ok(c)
    }
}

// ---------------------------------------------------------------------------
// Heater lock state (reported, not configured)
// ---------------------------------------------------------------------------

/// Why the heater is locked (docs/SAFETY.md, "Thermal interlock").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HeaterLockReason {
    /// IR temperature exceeded the cut-off in `overtemp_reads` consecutive
    /// good reads. Clears when a fresh reading is below
    /// `cutoff - cutoff_clear_margin_c`.
    OverTemperature { ir_c: f64, cutoff_c: f64 },
}

/// The heater lock of one reactor, as reported in `ReactorInfo::heater_lock`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeaterLock {
    /// The trip that caused the current lock.
    pub reason: HeaterLockReason,
    /// When the lock was set (HAL wall clock).
    pub since: EpochMs,
    /// Always `false`: the latch was removed. Kept so that the type and its
    /// wire format stay unchanged for existing clients.
    pub latched: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_test_profile_and_valid() {
        let d = SafetyConfig::default();
        assert_eq!(d.profile, SafetyProfile::Test);
        assert_eq!(d.max_setpoint_c, 35.0);
        assert_eq!(d.heater_cutoff_c, 36.0);
        d.validate().unwrap();
        SafetyConfig::production().validate().unwrap();
        assert_eq!(SafetyProfile::default(), SafetyProfile::Test);
    }

    #[test]
    fn production_values_match_plan() {
        let p = SafetyConfig::production();
        assert_eq!((p.min_setpoint_c, p.max_setpoint_c, p.heater_cutoff_c), (0.0, 50.0, 52.0));
        assert_eq!(p.max_heat_ttl, Duration::from_secs(120));
        assert_eq!(p.max_pump_run, Duration::from_secs(300));
        assert_eq!(p.max_pulse, Duration::from_secs(3600));
        assert_eq!(p.default_lease, Duration::from_secs(30));
    }

    #[test]
    fn validation_rejects_loosening() {
        let mut c = SafetyConfig::test();
        c.max_setpoint_c = 40.0;
        c.heater_cutoff_c = 42.0;
        assert!(c.validate().is_err(), "test profile cannot exceed 35/36");
        let mut p = SafetyConfig::production();
        p.heater_cutoff_c = 60.0;
        assert!(p.validate().is_err());
        let mut p = SafetyConfig::production();
        p.max_heater_duty = 1.5;
        assert!(p.validate().is_err());
    }

    #[test]
    fn config_round_trips_through_json_in_seconds() {
        let c = SafetyConfig::test();
        let j = serde_json::to_value(&c).unwrap();
        assert_eq!(j["profile"], "test");
        assert_eq!(j["max_heat_ttl"], 30.0);
        let back: SafetyConfig = serde_json::from_value(j).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn partial_config_starts_from_profile_defaults() {
        let c: SafetyConfig = serde_json::from_str(r#"{"profile": "production"}"#).unwrap();
        assert_eq!(c, SafetyConfig::production());
        let c: SafetyConfig = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(c, SafetyConfig::test());
        let c: SafetyConfig = serde_json::from_str(r#"{"max_setpoint_c": 30.0, "heater_cutoff_c": 31.0}"#).unwrap();
        assert_eq!((c.profile, c.max_setpoint_c), (SafetyProfile::Test, 30.0));
        assert!(serde_json::from_str::<SafetyConfig>(r#"{"max_setpoint_c": 40.0}"#).is_err());
        assert!(serde_json::from_str::<SafetyConfig>(r#"{"bogus": 1}"#).is_err());
    }

    #[test]
    fn max_pulse_is_validated_and_overridable() {
        let c: SafetyConfig = serde_json::from_str(r#"{"max_pulse": 7200.0}"#).unwrap();
        assert_eq!(c.max_pulse, Duration::from_secs(7200));
        assert!(serde_json::from_str::<SafetyConfig>(r#"{"max_pulse": 86401.0}"#).is_err());
        assert!(serde_json::from_str::<SafetyConfig>(r#"{"max_pulse": 0.0}"#).is_err());
        let mut c = SafetyConfig::test();
        c.max_pulse = Duration::from_secs(86_400);
        c.validate().unwrap();
    }

    #[test]
    fn spinup_matches_legacy() {
        assert!(stir_spinup(0.0).is_empty());
        assert_eq!(stir_spinup(0.3).len(), 1);
        assert_eq!(stir_spinup(0.5).len(), 2);
        assert_eq!(stir_spinup(0.9).iter().map(|s| s.0).collect::<Vec<_>>(), vec![1.0, 0.5, 0.7]);
    }
}
