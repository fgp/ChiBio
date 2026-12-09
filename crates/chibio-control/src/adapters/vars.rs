//! The standard variables of a reactor (docs/SCRIPTING.md §4.2, §4.4):
//! raw actuator variables, their configuration, sensors, calibration, device
//! info. [`declare_standard`] registers them in a [`Store`].
//!
//! Ranges honour the HAL's safety envelope (`SafetyConfig`): `heater.duty`
//! is capped at `max_heater_duty`, `stir.level` at `max_stir`, pump periods
//! at `max_pump_run`.

use chibio_api::control::ControlResult;
use chibio_api::safety::SafetyConfig;
use chibio_api::vars::{Owner, Value, VarKind, VarMeta, VarName, VarType};

use crate::store::Store;

/// Default pump period in seconds (legacy: 60 s × 1.05).
pub const DEFAULT_PUMP_PERIOD_S: f64 = 63.0;
/// Default `led_v.scale` (legacy `ScaleFactor`).
pub const DEFAULT_LEDV_SCALE: f64 = 0.4;
/// Legacy `OD0` default (raw laser reading of a blank).
pub const DEFAULT_OD_ZERO: f64 = 65000.0;
/// Legacy laser calibration constants (`LASERa`, `LASERb`).
pub const DEFAULT_OD_CAL_A: f64 = 0.226;
pub const DEFAULT_OD_CAL_B: f64 = 1.833;
/// Legacy limits of `od.zero`.
pub const OD_ZERO_RANGE: (f64, f64) = (0.0, 100_000.0);

/// Static device facts for the `device.*` variables (updated later by the
/// sampler).
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceFacts {
    pub id: String,
    pub slot: String,
    pub led_version: i64,
    pub boot_epoch: i64,
}

fn meta(name: &str, kind: VarKind, ty: VarType, default: Value) -> VarMeta {
    VarMeta {
        name: VarName::new(name).expect("valid standard name"),
        kind,
        ty,
        unit: None,
        min: None,
        max: None,
        default,
        writable: false,
        record: false,
        persist: false,
        role: None,
        owner: if matches!(kind, VarKind::Raw | VarKind::RawConfig) {
            Owner::None
        } else {
            Owner::Runtime
        },
        description: None,
    }
}

fn raw(name: &str, min: f64, max: f64, default: f64, record: bool, desc: &str) -> VarMeta {
    VarMeta {
        min: Some(min),
        max: Some(max),
        writable: true,
        record,
        persist: true,
        description: Some(desc.into()),
        ..meta(name, VarKind::Raw, VarType::Float, Value::Float(default))
    }
}

fn config(name: &str, unit: &str, min: f64, max: f64, default: f64, desc: &str) -> VarMeta {
    VarMeta {
        unit: Some(unit.into()),
        min: Some(min),
        max: Some(max),
        writable: true,
        persist: true,
        description: Some(desc.into()),
        ..meta(
            name,
            VarKind::RawConfig,
            VarType::Float,
            Value::Float(default),
        )
    }
}

fn sensor(name: &str, unit: &str, desc: &str) -> VarMeta {
    VarMeta {
        unit: Some(unit.into()),
        record: false,
        description: Some(desc.into()),
        ..meta(name, VarKind::Sensor, VarType::Float, Value::Float(0.0))
    }
}

/// All standard variables, for the given safety config.
pub fn standard_vars(safety: &SafetyConfig, dev: &DeviceFacts) -> Vec<VarMeta> {
    let mut v = vec![
        raw(
            "heater.duty",
            0.0,
            safety.max_heater_duty,
            0.0,
            true,
            "heater duty (applied with a TTL, renewed while the owner is healthy)",
        ),
        raw(
            "stir.level",
            0.0,
            safety.max_stir,
            0.0,
            true,
            "stirrer level (the HAL spins up; use 0.5)",
        ),
        raw(
            "uv.level",
            0.0,
            1.0,
            0.0,
            false,
            "UV level (applied with a TTL)",
        ),
        raw("laser.level", 0.0, 1.0, 0.0, false, "650 nm laser level"),
    ];
    for l in 'a'..='i' {
        v.push(raw(
            &format!("led_{l}.level"),
            0.0,
            1.0,
            0.0,
            false,
            &format!("LED{} level", l.to_ascii_uppercase()),
        ));
    }
    v.push(raw(
        "led_v.level",
        0.0,
        1.0,
        0.0,
        false,
        "virtual white LED (mixes LEDB and LEDI)",
    ));
    v.push(config(
        "led_v.scale",
        "",
        0.0,
        1.0,
        DEFAULT_LEDV_SCALE,
        "blue share of the virtual white LED (legacy ScaleFactor)",
    ));
    let max_period = safety.max_pump_run.as_secs_f64().min(300.0);
    for n in 1..=4 {
        v.push(raw(
            &format!("pump{n}.rate"),
            -1.0,
            1.0,
            0.0,
            true,
            "pump rate, slow PWM over pump period",
        ));
        v.push(config(
            &format!("pump{n}.period"),
            "s",
            10.0_f64.min(max_period),
            max_period,
            DEFAULT_PUMP_PERIOD_S.min(max_period),
            "pump PWM period",
        ));
    }
    // Timed actions (`pump_run` / `pulse`, docs/SCRIPTING.md §5.1): status,
    // written by the runtime, read-only for scripts and the API. In their own
    // namespace `actions` (not the resource's: those are owned as a whole).
    let mut timed: Vec<String> = (1..=4).map(|n| format!("pump{n}")).collect();
    timed.extend(('a'..='i').map(|l| format!("led_{l}")));
    timed.extend(["uv".to_string(), "laser".to_string()]);
    for ns in &timed {
        v.push(VarMeta {
            description: Some("a timed action (pump_run / pulse) is running".into()),
            ..meta(&format!("actions.{ns}_running"), VarKind::Sensor, VarType::Bool, Value::Bool(false))
        });
        v.push(VarMeta {
            unit: Some("s".into()),
            description: Some("actual on-time of the last timed action".into()),
            ..meta(&format!("actions.{ns}_last_ran"), VarKind::Sensor, VarType::Float, Value::Float(0.0))
        });
        v.push(VarMeta {
            description: Some(
                "how the last timed action ended: completed, replaced, stopped, lease_lost, \
                 fault, hal_restart, error (empty: none yet)"
                    .into(),
            ),
            ..meta(
                &format!("actions.{ns}_last_reason"),
                VarKind::Sensor,
                VarType::String,
                Value::String(String::new()),
            )
        });
    }
    for (n, d) in [
        ("internal", "reactor board thermometer"),
        ("external", "air / media reference thermometer"),
        ("ir", "culture (IR) thermometer"),
    ] {
        v.push(sensor(&format!("temp.{n}"), "°C", d));
    }
    v.push(sensor("temp.age", "s", "age of the newest IR value"));
    v.push(VarMeta {
        min: Some(OD_ZERO_RANGE.0),
        max: Some(OD_ZERO_RANGE.1),
        writable: true,
        persist: true,
        description: Some("raw laser reading of a blank (legacy OD0)".into()),
        owner: Owner::Runtime,
        ..meta(
            "od.zero",
            VarKind::Calibration,
            VarType::Float,
            Value::Float(DEFAULT_OD_ZERO),
        )
    });
    for (n, d, desc) in [
        (
            "cal_a",
            DEFAULT_OD_CAL_A,
            "quadratic OD coefficient (legacy LASERa)",
        ),
        (
            "cal_b",
            DEFAULT_OD_CAL_B,
            "linear OD coefficient (legacy LASERb)",
        ),
    ] {
        v.push(VarMeta {
            writable: true,
            persist: true,
            description: Some(desc.into()),
            ..meta(
                &format!("od.{n}"),
                VarKind::Calibration,
                VarType::Float,
                Value::Float(d),
            )
        });
    }
    v.push(sensor("od.raw", "", "last raw laser reading of measure_od"));
    v.push(VarMeta {
        description: Some("device ID".into()),
        ..meta(
            "device.id",
            VarKind::Info,
            VarType::String,
            Value::String(dev.id.clone()),
        )
    });
    v.push(meta(
        "device.slot",
        VarKind::Info,
        VarType::String,
        Value::String(dev.slot.clone()),
    ));
    v.push(VarMeta {
        min: Some(0.0),
        max: Some(2.0),
        ..meta(
            "device.led_version",
            VarKind::Info,
            VarType::Int,
            Value::Int(dev.led_version),
        )
    });
    v.push(meta(
        "device.boot_epoch",
        VarKind::Info,
        VarType::Int,
        Value::Int(dev.boot_epoch),
    ));
    v
}

/// Declares the standard variables in `store`.
pub fn declare_standard(
    store: &Store,
    safety: &SafetyConfig,
    dev: &DeviceFacts,
) -> ControlResult<()> {
    store.declare_many(standard_vars(safety, dev))
}
