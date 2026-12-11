//! The CLAUDE.md test limits, enforced by `chibioctl` itself for every
//! command that drives outputs, whatever the HAL or the store would allow.
//!
//! * Heater: never directly (`hw.heater.*` is refused); only through a
//!   temperature set-point (role `temperature_setpoint`, e.g.
//!   `thermostat.target`) of at most 35 °C.
//! * Pumps and UV: no direct writes (`hw.pump*.*`, `hw.uv.*`); the tubing is not
//!   connected, and the scripts' pumping is bounded by their own settings.
//! * Stirrer, LEDs, laser: levels ≤ 0.5.
//! * `reactor activate` needs every
//!   temperature set-point ≤ 35 (the std script's default
//!   is the legacy 37 °C, which the store clamps to the cap, but the limit is
//!   checked here too). A run configuration has no initial values any more:
//!   set the inputs first (`reactor set`), then activate.
//!
//! The limits are lifted with `--no-test-limits`.

use anyhow::{Result, bail};
use chibio_api::vars::{Value, VarEntry, VarKind, VarRole, VarSnapshot};

/// Maximum set-point in tests (°C).
pub const MAX_SETPOINT_C: f64 = 35.0;
/// Maximum level of the stirrer, LEDs and laser in tests.
pub const MAX_LEVEL: f64 = 0.5;

/// Checks an API write of `entry` to `value`.
pub fn check_set(entry: &VarEntry, value: &Value) -> Result<()> {
    let name = entry.meta.name.as_str();
    let ns = entry.meta.name.group().unwrap_or("");
    if entry.meta.role == Some(VarRole::TemperatureSetpoint) || name == "thermostat.target" {
        check_setpoint(name, value)?;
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

fn check_setpoint(name: &str, value: &Value) -> Result<()> {
    match value.as_f64() {
        Some(x) if x <= MAX_SETPOINT_C => Ok(()),
        Some(x) => bail!("test limits: {name} = {x} °C exceeds {MAX_SETPOINT_C} °C"),
        None => Ok(()), // a type error; the reactor rejects it
    }
}

/// Checks the activation of script `name` `vars`:
/// the reactor's current variables.
pub fn check_activation(
    name: &str,
    vars: &VarSnapshot,
) -> Result<()> {
    for v in &vars.vars {
        let n = v.meta.name.as_str();
        let in_script = n.split('.').next() == Some(name);
        if in_script
            && (v.meta.role == Some(VarRole::TemperatureSetpoint) || n == "thermostat.target")
        {
            check_set(v, &v.value)?;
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
                controlled_by: None,
                description: None,
                label: None,
                group: None,
                advanced: false,
                choices: Vec::new(),
                step: None,
                precision: None,
                plot: None,
                overview: false,
            },
            value: Value::Float(0.0),
            updated: None,
        }
    }

    #[test]
    fn direct_writes() {
        assert!(
            check_set(
                &entry("hw.heater.duty", VarKind::Raw, None),
                &Value::Float(0.1)
            )
            .is_err()
        );
        assert!(
            check_set(
                &entry("hw.pump1.dir", VarKind::Raw, None),
                &Value::Float(0.1)
            )
            .is_err()
        );
        assert!(
            check_set(
                &entry("hw.uv.level", VarKind::Raw, None),
                &Value::Float(0.1)
            )
            .is_err()
        );
        assert!(
            check_set(
                &entry("hw.stir.level", VarKind::Raw, None),
                &Value::Float(0.5)
            )
            .is_ok()
        );
        assert!(
            check_set(
                &entry("hw.stir.level", VarKind::Raw, None),
                &Value::Float(0.6)
            )
            .is_err()
        );
        let sp = entry(
            "thermostat.target",
            VarKind::Bidirectional,
            Some(VarRole::TemperatureSetpoint),
        );
        assert!(check_set(&sp, &Value::Float(30.0)).is_ok());
        assert!(check_set(&sp, &Value::Float(36.0)).is_err());
        assert!(
            check_set(
                &entry("cycle.mode", VarKind::Input, None),
                &Value::from("off")
            )
            .is_ok()
        );
    }

    #[test]
    fn activation() {
        let mut sp = entry(
            "thermostat.target",
            VarKind::Bidirectional,
            Some(VarRole::TemperatureSetpoint),
        );
        sp.value = Value::Float(30.0);
        let snap = |v: VarEntry| VarSnapshot { version: 1, taken_at: chibio_clock::EpochMs(0), vars: vec![v] };
        assert!(check_activation("thermostat", &snap(sp.clone())).is_ok());
        sp.value = Value::Float(37.0);
        assert!(check_activation("thermostat", &snap(sp.clone())).is_err());
        // Another script's variables are not looked at.
        assert!(check_activation("cycle", &snap(sp)).is_ok());
    }
}
