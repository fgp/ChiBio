//! **The** table mapping legacy UI items to device variables.
//!
//! Everything that depends on variable names lives here, so that adjusting the
//! adapter to the standard scripts (`std/thermostat.rhai`, `std/cycle.rhai`,
//! docs/SCRIPTING.md) means editing this file only. Names marked *assumed*
//! are not yet fixed by SCRIPTING.md (the scripts are written in parallel):
//! the adapter degrades gracefully when a variable does not exist (reads show
//! the default, writes fail with a message in the status terminal).
//!
//! See docs/UI-ADAPTER.md for the user-facing version of this table.

use chibio_api::vars::Value;

/// A literal that can live in a `const`.
#[derive(Clone, Copy, Debug)]
pub enum Lit {
    Bool(bool),
    Str(&'static str),
}

impl Lit {
    pub fn value(self) -> Value {
        match self {
            Lit::Bool(b) => Value::Bool(b),
            Lit::Str(s) => Value::String(s.to_string()),
        }
    }

    pub fn matches(self, v: &Value) -> bool {
        match (self, v) {
            (Lit::Bool(a), Value::Bool(b)) => a == *b,
            (Lit::Str(a), Value::String(b)) => a == b,
            _ => false,
        }
    }
}

/// How the legacy `ON` flag of an item maps onto variables.
#[derive(Clone, Copy, Debug)]
pub enum OnSpec {
    /// ON = the item's own variable is non-zero (raw outputs: the level *is*
    /// the output). Switching on writes the remembered target, off writes 0.
    NonZero,
    /// No ON flag (legacy `ON` is always 0): plain parameters such as `Volume`.
    NoFlag,
    /// ON = `var == on`; switching writes `on` / `off`.
    Var { var: &'static str, on: Lit, off: Lit },
}

/// One legacy item (the `<item>` of `/SetOutputTarget/<item>/…`).
#[derive(Clone, Copy, Debug)]
pub struct Item {
    /// Legacy name, as in URLs and `sysData`.
    pub name: &'static str,
    /// The variable holding the legacy `target` (empty: the item has none).
    pub var: &'static str,
    /// Legacy range; `SetOutputTarget` clamps into it (the reactor still
    /// validates and may reject, e.g. setpoints above the safety cap).
    pub min: f64,
    pub max: f64,
    /// Legacy default target.
    pub default: f64,
    pub on: OnSpec,
    /// Pumps: signed rate, `/Direction` flips the sign.
    pub signed: bool,
}

const fn level(name: &'static str, var: &'static str, default: f64) -> Item {
    Item { name, var, min: 0.0, max: 1.0, default, on: OnSpec::NonZero, signed: false }
}

const fn pump(name: &'static str, var: &'static str) -> Item {
    Item { name, var, min: -1.0, max: 1.0, default: 0.0, on: OnSpec::NonZero, signed: true }
}

/// Every item the adapter knows. `Heat` is deliberately absent: the legacy UI
/// never exposes it (the thermostat drives the heater).
pub const ITEMS: &[Item] = &[
    level("LEDA", "led_a.level", 0.1),
    level("LEDB", "led_b.level", 0.1),
    level("LEDC", "led_c.level", 0.1),
    level("LEDD", "led_d.level", 0.1),
    level("LEDE", "led_e.level", 0.1),
    level("LEDF", "led_f.level", 0.1),
    level("LEDG", "led_g.level", 0.1),
    level("LEDH", "led_h.level", 0.1),
    level("LEDI", "led_i.level", 0.1),
    level("LEDV", "led_v.level", 0.1),
    level("LASER650", "laser.level", 0.5),
    level("UV", "uv.level", 0.5),
    level("Stir", "stir.level", 0.5),
    pump("Pump1", "pump1.rate"),
    pump("Pump2", "pump2.rate"),
    pump("Pump3", "pump3.rate"),
    pump("Pump4", "pump4.rate"),
    // Thermostat: target = exported setpoint; ON = the script's `enabled` export.
    Item {
        name: "Thermostat",
        var: "thermostat.target",
        min: 0.0,
        max: 50.0,
        default: 37.0,
        on: OnSpec::Var { var: "thermostat.enabled", on: Lit::Bool(true), off: Lit::Bool(false) },
        signed: false,
    },
    // Turbidostat: target = `cycle.od_target`; ON = `cycle.mode == "turbidostat"`.
    Item {
        name: "OD",
        var: "cycle.od_target",
        min: 0.0,
        max: 10.0,
        default: 0.5,
        on: OnSpec::Var { var: "cycle.mode", on: Lit::Str("turbidostat"), off: Lit::Str("off") },
        signed: false,
    },
    // Culture volume in ml (assumed `cycle.volume_ml`, SCRIPTING.md §9.2); no ON flag.
    Item {
        name: "Volume",
        var: "cycle.volume_ml",
        min: 0.0,
        max: 50.0,
        default: 20.0,
        on: OnSpec::NoFlag,
        signed: false,
    },
    // Zigzag growth-rate estimation (assumed `cycle.zigzag`: bool option; no target).
    Item {
        name: "Zigzag",
        var: "",
        min: 0.0,
        max: 0.0,
        default: 0.0,
        on: OnSpec::Var { var: "cycle.zigzag", on: Lit::Bool(true), off: Lit::Bool(false) },
        signed: false,
    },
];

/// Looks an item up by its legacy name.
pub fn item(name: &str) -> Option<&'static Item> {
    ITEMS.iter().find(|i| i.name == name)
}

// --- other variables the adapter reads ---------------------------------------

pub const OD_VALUE: &str = "cycle.od";
pub const OD_ZERO: &str = "od.zero";
pub const OD_RAW: &str = "od.raw";
pub const OD_CAL_A: &str = "od.cal_a";
pub const OD_CAL_B: &str = "od.cal_b";
pub const LEDV_SCALE: &str = "led_v.scale";
/// Assumed: the zigzag growth-rate estimate exported by `cycle.rhai`.
pub const GROWTH_RATE: &str = "cycle.growth_rate";
pub const TEMP_INTERNAL: &str = "temp.internal";
pub const TEMP_EXTERNAL: &str = "temp.external";
pub const TEMP_IR: &str = "temp.ir";

/// Optional per-FP variables (all *assumed*; set best-effort, ignored if the
/// script does not declare them): `cycle.fp<n>_on` (bool), `_led`, `_base_band`,
/// `_emit1_band`, `_emit2_band` (strings), `_gain` (int); readouts `_base`,
/// `_emit1`, `_emit2` (floats).
pub fn fp_var(n: usize, field: &str) -> String {
    format!("cycle.fp{n}_{field}")
}

/// `sysData` arrays filled from `history()`: `(legacy object, array key, variable)`.
/// `time.record` (experiment seconds) is added separately.
pub fn record_columns() -> Vec<(String, &'static str, String)> {
    let mut v: Vec<(String, &'static str, String)> = vec![
        ("OD".into(), "record", OD_VALUE.into()),
        ("OD".into(), "targetrecord", "cycle.od_target".into()),
        ("Thermostat".into(), "record", "thermostat.target".into()),
        ("ThermometerIR".into(), "record", TEMP_IR.into()),
        ("ThermometerInternal".into(), "record", TEMP_INTERNAL.into()),
        ("ThermometerExternal".into(), "record", TEMP_EXTERNAL.into()),
        ("GrowthRate".into(), "record", GROWTH_RATE.into()),
    ];
    for n in 1..=4 {
        v.push((format!("Pump{n}"), "record", format!("pump{n}.rate")));
    }
    for n in 1..=3 {
        v.push((format!("FP{n}"), "BaseRecord", fp_var(n, "base")));
        v.push((format!("FP{n}"), "Emit1Record", fp_var(n, "emit1")));
        v.push((format!("FP{n}"), "Emit2Record", fp_var(n, "emit2")));
    }
    v
}

/// Legacy labels of the LED channels (for `sysData`, informational).
pub fn wavelength(item: &str) -> Option<&'static str> {
    Some(match item {
        "LEDA" => "395",
        "LEDB" => "457",
        "LEDC" => "500",
        "LEDD" => "523",
        "LEDE" => "595",
        "LEDF" => "623",
        "LEDG" => "6500K",
        "LEDH" => "600",
        "LEDI" => "550",
        "LEDV" => "White",
        "UV" => "UV",
        _ => return None,
    })
}
