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
//! * `reactor activate` of a script that owns the heater needs the test
//!   profile and every temperature set-point ≤ 35 (the std script's default
//!   is the legacy 37 °C, which the store clamps to the cap, but the limit is
//!   checked here too). A run configuration has no initial values any more:
//!   set the options first (`reactor set`), then activate.
//!
//! The limits are lifted only with `--no-test-limits`, which is refused
//! unless the HAL reports the production safety profile.

use anyhow::{Result, bail};
use chibio_api::safety::SafetyProfile;
use chibio_api::vars::{Value, VarEntry, VarKind, VarRole, VarSnapshot};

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

/// Checks the activation of script `name` (`owns`: its resources). `vars`:
/// the reactor's current variables.
pub fn check_activation(
    name: &str,
    owns: &[String],
    vars: &VarSnapshot,
    profile: Option<SafetyProfile>,
) -> Result<()> {
    if owns.iter().any(|o| o == "heater") && profile != Some(SafetyProfile::Test) {
        bail!(
            "test limits: a script that owns the heater needs the HAL's test safety profile (it reports {profile:?})"
        );
    }
    for v in &vars.vars {
        let n = v.meta.name.as_str();
        let in_script = n.split('.').next() == Some(name);
        if in_script
            && (v.meta.role == Some(VarRole::TemperatureSetpoint) || n == "thermostat.target")
        {
            check_set(v, &v.value, profile)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chibio_api::vars::{Owner, VarMeta, VarName, VarType};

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
                label: None,
                group: None,
                advanced: false,
                choices: Vec::new(),
                step: None,
                precision: None,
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
    fn activation() {
        let t = Some(SafetyProfile::Test);
        let mut sp = entry(
            "thermostat.target",
            VarKind::Exported,
            Some(VarRole::TemperatureSetpoint),
        );
        sp.value = Value::Float(30.0);
        let snap = |v: VarEntry| VarSnapshot { version: 1, taken_at: chibio_clock::EpochMs(0), vars: vec![v] };
        let owns = vec!["heater".to_string()];
        assert!(check_activation("thermostat", &owns, &snap(sp.clone()), t).is_ok());
        assert!(check_activation("thermostat", &owns, &snap(sp.clone()), None).is_err());
        sp.value = Value::Float(37.0);
        assert!(check_activation("thermostat", &owns, &snap(sp.clone()), t).is_err());
        // Another script's variables are not looked at.
        assert!(check_activation("cycle", &[], &snap(sp), t).is_ok());
    }
}
