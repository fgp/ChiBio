//! **The** table mapping legacy UI items to device variables.
//!
//! Everything that depends on variable names lives here. The names are the
//! real ones of the standard scripts (`scripts/std/*.rhai`, docs/SCRIPTING.md
//! section 11) and of the raw resources; `tests/std_vars.rs` loads those
//! scripts and checks that **every variable named in this file exists, has a
//! compatible type and is writable where the adapter writes it**, so a rename
//! in a script breaks the build here instead of silently breaking the UI.
//! [`refs`] is the list that test walks; add new names there.
//!
//! Option or export? Script *options* (`cycle.mode`, `cycle.volume_ml`,
//! `cycle.stir_level`, ...) are the user parameters and can always be
//! written. *Exports* are outputs (`cycle.od`, `cycle.growth_rate`) except
//! the writable ones (`thermostat.target`, `thermostat.enabled`,
//! `cycle.od_target`). Raw variables (`led_a.level`, `pump3.rate`) are manual
//! control and are refused (`resource_busy`) while a script owns them.
//!
//! See docs/UI-ADAPTER.md for the user-facing version of this table.

use chibio_api::vars::{VarType, Value};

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

    fn ty(self) -> Ty {
        match self {
            Lit::Bool(_) => Ty::Bool,
            Lit::Str(_) => Ty::Str,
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
    /// `default_on`: what the flag is while the variable has no value yet (the
    /// script default; the scripts are not loaded before the first start).
    Var { var: &'static str, on: Lit, off: Lit, default_on: bool },
}

/// A script-controlled replacement for a raw output: used instead of the raw
/// variable while the script that owns the resource is attached (e.g. the
/// stirrer, which `cycle` owns: its `stir_on` / `stir_level` options are the
/// user's knobs).
#[derive(Clone, Copy, Debug)]
pub struct Alt {
    /// The option holding the target (level).
    pub var: &'static str,
    /// Its ON flag (always an [`OnSpec::Var`]).
    pub on: OnSpec,
}

/// One legacy item (the `<item>` of `/SetOutputTarget/<item>/...`).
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
    /// Script option replacing `var` / `on` while that script is attached.
    pub alt: Option<Alt>,
    /// Pumps owned by the cycle: the `+1 / -1` direction option (empty: none).
    /// While it exists, `/Direction` writes it instead of flipping the rate.
    pub dir: &'static str,
}

const fn level(name: &'static str, var: &'static str, default: f64) -> Item {
    Item { name, var, min: 0.0, max: 1.0, default, on: OnSpec::NonZero, signed: false, alt: None, dir: "" }
}

const fn pump(name: &'static str, var: &'static str, dir: &'static str) -> Item {
    Item { name, var, min: -1.0, max: 1.0, default: 0.0, on: OnSpec::NonZero, signed: true, alt: None, dir }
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
    // Stirrer: `cycle` owns `stir` while attached; its options are the knobs
    // (`stir_on`, `stir_level`; applied at the end of the next cycle). Without
    // the cycle script the raw `stir.level` is used.
    Item {
        name: "Stir",
        var: "stir.level",
        min: 0.0,
        max: 1.0,
        default: 0.5,
        on: OnSpec::NonZero,
        signed: false,
        alt: Some(Alt {
            var: "cycle.stir_level",
            on: OnSpec::Var { var: "cycle.stir_on", on: Lit::Bool(true), off: Lit::Bool(false), default_on: true },
        }),
        dir: "",
    },
    // Pumps 1 and 2 belong to `cycle` during a run (manual writes answer
    // `resource_busy`); the direction is an option of the cycle.
    pump("Pump1", "pump1.rate", "cycle.pump1_direction"),
    pump("Pump2", "pump2.rate", "cycle.pump2_direction"),
    pump("Pump3", "pump3.rate", ""),
    pump("Pump4", "pump4.rate", ""),
    // Thermostat: target = exported setpoint; ON = the script's `enabled` export.
    Item {
        name: "Thermostat",
        var: "thermostat.target",
        min: 0.0,
        max: 50.0,
        default: 37.0,
        on: OnSpec::Var { var: "thermostat.enabled", on: Lit::Bool(true), off: Lit::Bool(false), default_on: true },
        signed: false,
        alt: None,
        dir: "",
    },
    // Turbidostat: target = `cycle.od_target` (export); ON = `cycle.mode` (option) is "turbidostat".
    Item {
        name: "OD",
        var: "cycle.od_target",
        min: 0.0,
        max: 10.0,
        default: 0.5,
        on: OnSpec::Var { var: "cycle.mode", on: Lit::Str("turbidostat"), off: Lit::Str("off"), default_on: true },
        signed: false,
        alt: None,
        dir: "",
    },
    // Culture volume in ml (option `volume_ml`, minimum 1 in the script); no ON flag.
    Item {
        name: "Volume",
        var: "cycle.volume_ml",
        min: 1.0,
        max: 50.0,
        default: 20.0,
        on: OnSpec::NoFlag,
        signed: false,
        alt: None,
        dir: "",
    },
    // Zigzag growth-rate estimation (option `zigzag`; no target).
    Item {
        name: "Zigzag",
        var: "",
        min: 0.0,
        max: 0.0,
        default: 0.0,
        on: OnSpec::Var { var: "cycle.zigzag", on: Lit::Bool(true), off: Lit::Bool(false), default_on: false },
        signed: false,
        alt: None,
        dir: "",
    },
];

/// Looks an item up by its legacy name.
pub fn item(name: &str) -> Option<&'static Item> {
    ITEMS.iter().find(|i| i.name == name)
}

// --- other variables the adapter reads ---------------------------------------

pub const OD_VALUE: &str = "cycle.od";
pub const OD_TARGET: &str = "cycle.od_target";
pub const OD_ZERO: &str = "od.zero";
pub const OD_RAW: &str = "od.raw";
pub const OD_CAL_A: &str = "od.cal_a";
pub const OD_CAL_B: &str = "od.cal_b";
pub const LEDV_SCALE: &str = "led_v.scale";
/// The zigzag growth-rate estimate exported by `cycle.rhai` (1/h).
pub const GROWTH_RATE: &str = "cycle.growth_rate";
/// Number of the current cycle (export of `cycle.rhai`).
pub const CYCLES: &str = "cycle.cycles";
pub const MODE: &str = "cycle.mode";
pub const CHEMOSTAT_P1: &str = "cycle.chemostat_p1";
pub const ZIGZAG_WIDTH: &str = "cycle.zigzag_width";
pub const HEATER_DUTY: &str = "heater.duty";
pub const TEMP_INTERNAL: &str = "temp.internal";
pub const TEMP_EXTERNAL: &str = "temp.external";
pub const TEMP_IR: &str = "temp.ir";

/// The script that owns the stirrer and pumps and provides the experiment cycle.
pub const CYCLE_SCRIPT: &str = "cycle";

/// Per-FP variables of `cycle.rhai`: `cycle.fp<n>_<field>` with `field` one of
/// [`FP_OPTIONS`] (writes) or [`FP_READOUTS`] (exports, read).
pub fn fp_var(n: usize, field: &str) -> String {
    format!("cycle.fp{n}_{field}")
}

/// `(field, type)` of the FP options (legacy `SetFPMeasurement`).
pub const FP_OPTIONS: &[(&str, Ty)] = &[
    ("enabled", Ty::Bool),
    ("led", Ty::Str),
    ("base_band", Ty::Str),
    ("emit1_band", Ty::Str),
    ("emit2_band", Ty::Str),
    ("gain", Ty::Int),
];
/// The FP readouts exported by the cycle (the legacy `Base`, `Emit1`, `Emit2`).
pub const FP_READOUTS: [&str; 3] = ["base", "emit1", "emit2"];

// --- light actuation (std/light.rhai) ----------------------------------------

pub const LIGHT_SCRIPT: &str = "light";
/// Option: legacy `Light.ON` (the script is attached *and* this is true).
pub const LIGHT_ENABLED: &str = "light.enabled";
/// Option: `"LEDA".."LEDG"` or `"LASER650"` (legacy `Light.Excite`).
pub const LIGHT_LED: &str = "light.led";
/// Option: the LED level while on (legacy: the LED's own target).
pub const LIGHT_LEVEL: &str = "light.level";
/// Export: the LED is on right now.
pub const LIGHT_ACTIVE: &str = "light.active";
/// The LEDs `light.rhai` can drive (the others would tie `led_v` together).
pub const LIGHT_LEDS: &[&str] = &["LEDA", "LEDB", "LEDC", "LEDD", "LEDE", "LEDF", "LEDG", "LASER650"];

// --- custom programs (std/custom/c1..c6.rhai) ---------------------------------

/// One legacy custom program and the script that replaces it.
#[derive(Clone, Copy, Debug)]
pub struct Custom {
    /// Legacy name (`"C1"`), as in `/SetCustom/<Program>/<Status>`.
    pub program: &'static str,
    /// Script name = namespace (`"c1"`).
    pub script: &'static str,
    /// Option that receives the legacy `Status` argument (set-point, or the
    /// start time point for C4-C6).
    pub status_set: &'static str,
    /// Variable shown as the legacy `Custom.Status`.
    pub status_show: &'static str,
    /// Exports shown as `param1..param3` (empty: none).
    pub params: [&'static str; 3],
}

pub const CUSTOMS: &[Custom] = &[
    Custom { program: "C1", script: "c1", status_set: "setpoint", status_show: "setpoint", params: ["green", "red", "integral"] },
    Custom { program: "C2", script: "c2", status_set: "setpoint", status_show: "setpoint", params: ["uv_level", "integral", ""] },
    Custom { program: "C3", script: "c3", status_set: "setpoint", status_show: "setpoint", params: ["uv_level", "integral", "integral2"] },
    Custom { program: "C4", script: "c4", status_set: "start", status_show: "timept", params: ["uv_level", "", ""] },
    Custom { program: "C5", script: "c5", status_set: "start", status_show: "timept", params: ["uv_level", "dose_s", ""] },
    Custom { program: "C6", script: "c6", status_set: "start", status_show: "timept", params: ["uv_level", "dose_s", ""] },
];

pub fn custom(program: &str) -> Option<&'static Custom> {
    CUSTOMS.iter().find(|c| c.program.eq_ignore_ascii_case(program))
}

impl Custom {
    pub fn var(&self, field: &str) -> String {
        format!("{}.{field}", self.script)
    }
}

/// The library path of a standard script: `std/<name>.rhai`, custom programs
/// in `std/custom/`.
pub fn library_path(script: &str) -> String {
    if CUSTOMS.iter().any(|c| c.script == script) {
        format!("std/custom/{script}.rhai")
    } else {
        format!("std/{script}.rhai")
    }
}

/// `sysData` arrays filled from `history()`: `(legacy object, array key, variable)`.
/// `time.record` (experiment seconds) is added separately. These are keys of
/// the `sample` records (`record`-flagged variables, and the cycle's
/// `record(#{..})` rows, which are named `cycle.<key>`); the `manual.*` keys
/// of manual-measurement samples are never requested.
pub fn record_columns() -> Vec<(String, &'static str, String)> {
    let mut v: Vec<(String, &'static str, String)> = vec![
        ("OD".into(), "record", OD_VALUE.into()),
        ("OD".into(), "targetrecord", OD_TARGET.into()),
        ("Thermostat".into(), "record", "thermostat.target".into()),
        ("ThermometerIR".into(), "record", "cycle.temp_ir".into()),
        ("ThermometerInternal".into(), "record", "cycle.temp_internal".into()),
        ("ThermometerExternal".into(), "record", "cycle.temp_external".into()),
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

/// A history key that only exists in the cycle's `record(#{..})` rows, not as
/// a variable (the sensors `temp.*` are not `record`-flagged; the cycle
/// records them as `temp_internal` / `temp_external` / `temp_ir`).
pub fn is_record_row_key(var: &str) -> bool {
    var.starts_with("cycle.temp_")
}

// --- the checked list ----------------------------------------------------------

/// The type a variable must have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ty {
    Float,
    Int,
    Bool,
    Str,
}

impl Ty {
    /// Whether a variable of type `t` is compatible: writes must match
    /// exactly, reads may take an `Int` for a `Float`.
    pub fn accepts(self, t: VarType, write: bool) -> bool {
        matches!(
            (self, t),
            (Ty::Float, VarType::Float) | (Ty::Int, VarType::Int) | (Ty::Bool, VarType::Bool) | (Ty::Str, VarType::String)
        ) || (!write && self == Ty::Float && t == VarType::Int)
    }
}

/// One variable the adapter relies on.
#[derive(Clone, Debug)]
pub struct VarRef {
    pub name: String,
    pub ty: Ty,
    /// The adapter writes it (it must be writable through the API).
    pub write: bool,
    /// Where it is used (for test failure messages).
    pub why: String,
}

/// Every variable named in this file, with the type the adapter assumes.
/// `tests/std_vars.rs` checks them against the real scripts.
pub fn refs() -> Vec<VarRef> {
    let mut out: Vec<VarRef> = vec![];
    let mut add = |name: &str, ty: Ty, write: bool, why: &str| {
        out.push(VarRef { name: name.to_string(), ty, write, why: why.to_string() });
    };
    for it in ITEMS {
        let why = format!("item {}", it.name);
        if !it.var.is_empty() {
            add(it.var, Ty::Float, true, &why);
        }
        let mut specs = vec![it.on];
        if let Some(a) = &it.alt {
            add(a.var, Ty::Float, true, &why);
            specs.push(a.on);
        }
        for o in specs {
            if let OnSpec::Var { var, on, .. } = o {
                add(var, on.ty(), true, &why);
            }
        }
        if !it.dir.is_empty() {
            add(it.dir, Ty::Float, true, &format!("{why} direction"));
        }
    }
    for (name, ty) in [
        (OD_VALUE, Ty::Float),
        (OD_ZERO, Ty::Float),
        (OD_RAW, Ty::Float),
        (OD_CAL_A, Ty::Float),
        (OD_CAL_B, Ty::Float),
        (LEDV_SCALE, Ty::Float),
        (GROWTH_RATE, Ty::Float),
        (CYCLES, Ty::Int),
        (CHEMOSTAT_P1, Ty::Float),
        (ZIGZAG_WIDTH, Ty::Float),
        (HEATER_DUTY, Ty::Float),
        (TEMP_INTERNAL, Ty::Float),
        (TEMP_EXTERNAL, Ty::Float),
        (TEMP_IR, Ty::Float),
        (LIGHT_ACTIVE, Ty::Bool),
    ] {
        add(name, ty, false, "read");
    }
    add(MODE, Ty::Str, true, "cycle mode");
    add(LIGHT_ENABLED, Ty::Bool, true, "light");
    add(LIGHT_LED, Ty::Str, true, "light");
    add(LIGHT_LEVEL, Ty::Float, true, "light");
    for n in 1..=3 {
        for (field, ty) in FP_OPTIONS {
            add(&fp_var(n, field), *ty, true, "FP option");
        }
        for field in FP_READOUTS {
            add(&fp_var(n, field), Ty::Float, false, "FP readout");
        }
    }
    for (obj, key, var) in record_columns() {
        if !is_record_row_key(&var) {
            add(&var, Ty::Float, false, &format!("history column {obj}.{key}"));
        }
    }
    for c in CUSTOMS {
        add(&c.var(c.status_set), Ty::Float, true, c.program);
        add(&c.var(c.status_show), Ty::Float, false, c.program);
        for p in c.params.iter().filter(|p| !p.is_empty()) {
            add(&c.var(p), Ty::Float, false, c.program);
        }
    }
    out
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
