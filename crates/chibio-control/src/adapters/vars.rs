//! The standard variables of a reactor (docs/controlscripts.md, "Raw variables" and "Sensors, calibration, device information"):
//! raw actuator variables, their configuration, sensors, calibration, device
//! info. [`declare_standard`] registers them in a [`Store`].
//!
//! Ranges honour the HAL's safety envelope (`SafetyConfig`): `hw.heater.duty`
//! is capped at `max_heater_duty`, `hw.stir.level` at `max_stir`, pump periods
//! at `max_pump_run`.

use chibio_api::control::ControlResult;
use chibio_api::safety::SafetyConfig;
use chibio_api::vars::{Owner, Value, VarKind, VarMeta, VarName, VarType};

use crate::store::Store;

/// Default pump period in seconds (legacy: 60 s × 1.05).
pub const DEFAULT_PUMP_PERIOD_S: f64 = 63.0;
/// Default `hw.led_v.scale` (legacy `ScaleFactor`).
pub const DEFAULT_LEDV_SCALE: f64 = 0.4;
/// Legacy laser calibration constants (`LASERa`, `LASERb`).
pub const DEFAULT_OD_CAL_A: f64 = 0.226;
pub const DEFAULT_OD_CAL_B: f64 = 1.833;

/// Static device facts for the `hw.<name>` variables (updated later by the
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
        label: None,
        group: None,
        advanced: false,
        choices: Vec::new(),
        step: None,
        precision: None,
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
            "hw.heater.duty",
            0.0,
            safety.max_heater_duty,
            0.0,
            true,
            "heater duty (applied with a TTL, renewed while the owner is healthy)",
        ),
        raw(
            "hw.stir.level",
            0.0,
            safety.max_stir,
            0.0,
            true,
            "stirrer level (the HAL spins up; use 0.5)",
        ),
        raw(
            "hw.uv.level",
            0.0,
            1.0,
            0.0,
            false,
            "UV level (applied with a TTL)",
        ),
        raw("hw.laser.level", 0.0, 1.0, 0.0, false, "650 nm laser level"),
    ];
    for l in 'a'..='i' {
        v.push(raw(
            &format!("hw.led_{l}.level"),
            0.0,
            1.0,
            0.0,
            false,
            &format!("LED{} level", l.to_ascii_uppercase()),
        ));
    }
    v.push(raw(
        "hw.led_v.level",
        0.0,
        1.0,
        0.0,
        false,
        "virtual white LED (mixes LEDB and LEDI)",
    ));
    v.push(config(
        "hw.led_v.scale",
        "",
        0.0,
        1.0,
        DEFAULT_LEDV_SCALE,
        "blue share of the virtual white LED (legacy ScaleFactor)",
    ));
    let max_period = safety.max_pump_run.as_secs_f64().min(300.0);
    for n in 1..=4 {
        v.push(raw(
            &format!("hw.pump{n}.rate"),
            -1.0,
            1.0,
            0.0,
            true,
            "pump rate, slow PWM over pump period",
        ));
        v.push(config(
            &format!("hw.pump{n}.period"),
            "s",
            10.0_f64.min(max_period),
            max_period,
            DEFAULT_PUMP_PERIOD_S.min(max_period),
            "pump PWM period",
        ));
    }
    for (n, d) in [
        ("internal", "reactor board thermometer"),
        ("external", "air / media reference thermometer"),
        ("ir", "culture (IR) thermometer"),
    ] {
        // Recorded at the source: every sample (after each handler run) carries them.
        v.push(VarMeta {
            record: true,
            ..sensor(&format!("hw.temp.{n}"), "°C", d)
        });
    }
    v.push(sensor("hw.temp.age", "s", "age of the newest IR value"));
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
                &format!("hw.od.{n}"),
                VarKind::Calibration,
                VarType::Float,
                Value::Float(d),
            )
        });
    }
    v.push(sensor("hw.od.raw", "", "last raw laser reading of measure_od_raw"));
    v.push(VarMeta {
        description: Some("device ID".into()),
        ..meta(
            "hw.id",
            VarKind::Info,
            VarType::String,
            Value::String(dev.id.clone()),
        )
    });
    v.push(meta(
        "hw.slot",
        VarKind::Info,
        VarType::String,
        Value::String(dev.slot.clone()),
    ));
    v.push(VarMeta {
        min: Some(0.0),
        max: Some(2.0),
        ..meta(
            "hw.led_version",
            VarKind::Info,
            VarType::Int,
            Value::Int(dev.led_version),
        )
    });
    v.push(meta(
        "hw.boot_epoch",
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
