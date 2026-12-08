//! The CLAUDE.md test limits, enforced by `chibioctl` itself for every
//! command that drives outputs, whatever the HAL or the store would allow.
//!
//! * Heater: never directly (`heater.*` is refused); only through a
//!   temperature set-point (role `temperature_setpoint`, e.g.
//!   `thermostat.target`) of at most 35 °C, and only while the HAL reports
//!   the **test** safety profile.
//! * Pumps and UV: no direct writes (`pump*.*`, `uv.*`); the tubing is not
//!   connected, and the scripts' pumping is bounded by their own settings.
//! * Stirrer, LEDs, laser: levels ≤ 0.5.
//! * `reactor start` with a thermostat attached needs an explicit
//!   `thermostat.target` ≤ 35 (the std script's default is the legacy 37 °C,
//!   which the store clamps to the cap, but the limit is checked here too).
//!
//! The limits are lifted only with `--no-test-limits`, which is refused
//! unless the HAL reports the production safety profile.

use anyhow::{Result, bail};
use chibio_api::control::RunConfig;
use chibio_api::safety::SafetyProfile;
use chibio_api::vars::{Value, VarEntry, VarKind, VarRole};

/// Maximum set-point in tests (°C).
pub const MAX_SETPOINT_C: f64 = 35.0;
/// Maximum level of the stirrer, LEDs and laser in tests.
pub const MAX_LEVEL: f64 = 0.5;

/// Checks an API write of `entry` to `value`. `profile`: the HAL's active
/// safety profile, if it could be read.
pub fn check_set(entry: &VarEntry, value: &Value, profile: Option<SafetyProfile>) -> Result<()> {
    let name = entry.meta.name.as_str();
    let ns = name.split('.').next().unwrap_or("");
    if entry.meta.role == Some(VarRole::TemperatureSetpoint) || name == "thermostat.target" {
        check_setpoint(name, value, profile)?;
        return Ok(());
    }
    if matches!(entry.meta.kind, VarKind::Raw | VarKind::RawConfig) {
        if ns == "heater" {
            bail!(
                "test limits: the heater is only driven through a thermostat set-point (≤ {MAX_SETPOINT_C} °C)"
            );
        }
        if ns == "uv" || ns.starts_with("pump") {
            bail!("test limits: no direct {ns} control (pumps/UV)");
        }
        if entry.meta.kind == VarKind::Raw {
            if let Some(x) = value.as_f64() {
                if x.abs() > MAX_LEVEL {
                    bail!("test limits: {name} = {x} exceeds {MAX_LEVEL}");
                }
            }
        }
    }
    Ok(())
}

fn check_setpoint(name: &str, value: &Value, profile: Option<SafetyProfile>) -> Result<()> {
    if profile != Some(SafetyProfile::Test) {
        bail!(
            "test limits: set-points only while the HAL runs the test safety profile (it reports {profile:?})"
        );
    }
    match value.as_f64() {
        Some(x) if x <= MAX_SETPOINT_C => Ok(()),
        Some(x) => bail!("test limits: {name} = {x} °C exceeds {MAX_SETPOINT_C} °C"),
        None => Ok(()), // a type error; the reactor rejects it
    }
}

/// Checks a run configuration before `configure`/`start`.
pub fn check_run_config(cfg: &RunConfig, profile: Option<SafetyProfile>) -> Result<()> {
    let has_thermostat = cfg.scripts.iter().any(|s| s.name == "thermostat");
    for (name, v) in &cfg.initial_values {
        let n = name.as_str();
        if n.ends_with(".target") && n.starts_with("thermostat") {
            check_setpoint(n, v, profile)?;
        }
        if n.starts_with("heater.") || n.starts_with("uv.") || n.starts_with("pump") {
            bail!("test limits: no initial value for {n}");
        }
    }
    if has_thermostat {
        let target = cfg
            .initial_values
            .iter()
            .find(|(n, _)| n.as_str() == "thermostat.target");
        if target.is_none() {
            bail!(
                "test limits: the thermostat needs an explicit --init thermostat.target=<°C ≤ {MAX_SETPOINT_C}> \
                 (its default is the legacy 37 °C)"
            );
        }
        if profile != Some(SafetyProfile::Test) {
            bail!(
                "test limits: a thermostat run needs the HAL's test safety profile (it reports {profile:?})"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chibio_api::control::{ScriptSource, ScriptSpec};
    use chibio_api::vars::{Owner, VarMeta, VarName, VarType};
    use std::collections::BTreeMap;

    fn entry(name: &str, kind: VarKind, role: Option<VarRole>) -> VarEntry {
        VarEntry {
            meta: VarMeta {
                name: VarName::new(name).unwrap(),
                kind,
                ty: VarType::Float,
                unit: None,
                min: None,
                max: None,
                default: Value::Float(0.0),
                writable: true,
                record: false,
                persist: false,
                role,
                owner: Owner::None,
                description: None,
            },
            value: Value::Float(0.0),
            updated: None,
        }
    }

    #[test]
    fn direct_writes() {
        let t = Some(SafetyProfile::Test);
        assert!(
            check_set(
                &entry("heater.duty", VarKind::Raw, None),
                &Value::Float(0.1),
                t
            )
            .is_err()
        );
        assert!(
            check_set(
                &entry("pump1.rate", VarKind::Raw, None),
                &Value::Float(0.1),
                t
            )
            .is_err()
        );
        assert!(
            check_set(
                &entry("uv.level", VarKind::Raw, None),
                &Value::Float(0.1),
                t
            )
            .is_err()
        );
        assert!(
            check_set(
                &entry("stir.level", VarKind::Raw, None),
                &Value::Float(0.5),
                t
            )
            .is_ok()
        );
        assert!(
            check_set(
                &entry("stir.level", VarKind::Raw, None),
                &Value::Float(0.6),
                t
            )
            .is_err()
        );
        let sp = entry(
            "thermostat.target",
            VarKind::Exported,
            Some(VarRole::TemperatureSetpoint),
        );
        assert!(check_set(&sp, &Value::Float(30.0), t).is_ok());
        assert!(check_set(&sp, &Value::Float(36.0), t).is_err());
        assert!(check_set(&sp, &Value::Float(30.0), Some(SafetyProfile::Production)).is_err());
        assert!(
            check_set(
                &entry("cycle.mode", VarKind::Option, None),
                &Value::from("off"),
                t
            )
            .is_ok()
        );
    }

    #[test]
    fn run_configs() {
        let t = Some(SafetyProfile::Test);
        let mut cfg = RunConfig::standard();
        assert!(
            check_run_config(&cfg, t).is_err(),
            "thermostat without a target"
        );
        cfg.initial_values.insert(
            VarName::new("thermostat.target").unwrap(),
            Value::Float(30.0),
        );
        assert!(check_run_config(&cfg, t).is_ok());
        assert!(check_run_config(&cfg, None).is_err());
        cfg.initial_values.insert(
            VarName::new("thermostat.target").unwrap(),
            Value::Float(37.0),
        );
        assert!(check_run_config(&cfg, t).is_err());
        let probe = RunConfig {
            scripts: vec![ScriptSpec {
                name: "probe".into(),
                source: ScriptSource::Inline {
                    code: String::new(),
                },
            }],
            initial_values: BTreeMap::new(),
        };
        assert!(check_run_config(&probe, None).is_ok());
    }
}
