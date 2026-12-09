//! Device-variable store DTOs (REFACTORING.md §5.4.1–§5.4.2;
//! docs/SCRIPTING.md "Device variables").
//!
//! The store itself (one per reactor process, WP 2.4) is not part of the
//! contract; these are the types it exposes through `ReactorControl` and
//! persists in checkpoints.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use chibio_clock::EpochMs;
use serde::{Deserialize, Serialize};

use crate::error::ParseError;
use crate::ids::ManualSession;

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

/// A variable name: `<namespace>.<name>`, e.g. `heater.duty`, `temp.ir`,
/// `thermostat.target`.
///
/// Both parts match `[a-z][a-z0-9_]{0,31}`. Exactly one dot. Namespaces are
/// either raw-resource / sensor namespaces defined by the runtime (see
/// docs/SCRIPTING.md for the list) or script names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct VarName(String);

/// Checks one identifier part (namespace, variable name or script name):
/// `[a-z][a-z0-9_]{0,31}`.
pub fn is_identifier(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_lowercase()
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

impl VarName {
    /// Validates `ns.name`.
    pub fn new(s: impl Into<String>) -> Result<Self, ParseError> {
        let s = s.into();
        match s.split_once('.') {
            Some((ns, n)) if is_identifier(ns) && is_identifier(n) => Ok(VarName(s)),
            _ => Err(ParseError::new("VarName", &s)),
        }
    }

    /// Builds from parts.
    pub fn from_parts(ns: &str, name: &str) -> Result<Self, ParseError> {
        VarName::new(format!("{ns}.{name}"))
    }

    /// The namespace (before the dot).
    pub fn namespace(&self) -> &str {
        self.0.split_once('.').map(|(a, _)| a).unwrap_or("")
    }

    /// The name (after the dot).
    pub fn name(&self) -> &str {
        self.0.split_once('.').map(|(_, b)| b).unwrap_or("")
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for VarName {
    type Error = ParseError;
    fn try_from(s: String) -> Result<Self, ParseError> {
        VarName::new(s)
    }
}

impl From<VarName> for String {
    fn from(v: VarName) -> String {
        v.0
    }
}

impl FromStr for VarName {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, ParseError> {
        VarName::new(s)
    }
}

impl fmt::Display for VarName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

// ---------------------------------------------------------------------------
// Values and types
// ---------------------------------------------------------------------------

/// A variable's type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VarType {
    Float,
    Int,
    Bool,
    String,
}

/// A variable value. Serialised untagged: `true`, `3`, `0.5`, `"text"`.
///
/// Coercion on write (the only one): an `Int` is accepted for a `Float`
/// variable and stored as `Float`; a `Float` with an integral value is
/// accepted for an `Int` variable. Non-finite floats are always rejected.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
}

impl Value {
    /// The value's own type.
    pub fn var_type(&self) -> VarType {
        match self {
            Value::Bool(_) => VarType::Bool,
            Value::Int(_) => VarType::Int,
            Value::Float(_) => VarType::Float,
            Value::String(_) => VarType::String,
        }
    }

    /// Numeric value as `f64` (ints converted), else `None`.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Bool(b) => write!(f, "{b}"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Float(x) => write!(f, "{x}"),
            Value::String(s) => write!(f, "{s:?}"),
        }
    }
}

impl From<f64> for Value {
    fn from(x: f64) -> Self {
        Value::Float(x)
    }
}
impl From<i64> for Value {
    fn from(x: i64) -> Self {
        Value::Int(x)
    }
}
impl From<bool> for Value {
    fn from(x: bool) -> Self {
        Value::Bool(x)
    }
}
impl From<&str> for Value {
    fn from(x: &str) -> Self {
        Value::String(x.to_string())
    }
}

// ---------------------------------------------------------------------------
// Metadata
// ---------------------------------------------------------------------------

/// Semantic roles that trigger store-enforced rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum VarRole {
    /// A temperature setpoint (°C). The store clamps the declared `min`/`max`
    /// into `[safety.min_setpoint_c, safety.max_setpoint_c]` (as reported by
    /// the HAL's health) and rejects writes outside it, from scripts and from
    /// the API alike (§5.2.3a). Must be a `Float`.
    TemperatureSetpoint,
}

/// What kind of variable this is (determines who may write it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VarKind {
    /// Desired value of a raw actuator resource (e.g. `heater.duty`). Written
    /// by the resource's owner (a script or `manual`); the runtime keeps the
    /// hardware matching it while the owner is healthy.
    Raw,
    /// Configuration of a raw resource (e.g. `pump1.period`, `led_v.scale`).
    /// Written by the resource's owner.
    RawConfig,
    /// A measured value maintained by the runtime (e.g. `temp.ir`). Read-only.
    Sensor,
    /// Per-device calibration (`od.cal_a`, …). Written through the API and the
    /// calibration action; persisted.
    Calibration,
    /// Device information (`device.id`, `device.slot`, …). Read-only.
    Info,
    /// Declared by a script with `export`: written by that script, and by the
    /// API if `writable`.
    Exported,
    /// Declared by a script with `option`: written only by the API (always
    /// writable there); read-only for the script.
    Option,
}

/// Who may write a variable now.
///
/// String form: `"runtime"`, `"none"`, `"manual:<session>"`, `"script:<name>"`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Owner {
    /// Maintained by the runtime (sensors, info). Nobody else writes it.
    Runtime,
    /// A raw resource nobody owns. A `manual_set` makes the writing session
    /// take it.
    None,
    /// A manual-control session (docs/UI-BACKEND.md B8). Lives only while
    /// the session is renewed.
    Manual(ManualSession),
    /// A script, by name.
    Script(String),
}

impl fmt::Display for Owner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Owner::Runtime => f.write_str("runtime"),
            Owner::None => f.write_str("none"),
            Owner::Manual(m) => write!(f, "manual:{m}"),
            Owner::Script(s) => write!(f, "script:{s}"),
        }
    }
}

impl FromStr for Owner {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, ParseError> {
        match s {
            "runtime" => Ok(Owner::Runtime),
            "none" => Ok(Owner::None),
            _ => match (s.strip_prefix("script:"), s.strip_prefix("manual:")) {
                (Some(n), _) if is_identifier(n) => Ok(Owner::Script(n.to_string())),
                (_, Some(m)) => ManualSession::new(m)
                    .map(Owner::Manual)
                    .map_err(|_| ParseError::new("Owner", s)),
                _ => Err(ParseError::new("Owner", s)),
            },
        }
    }
}

string_serde!(Owner);

/// Metadata of one variable (§5.4.1). Exposed through the API so a UI can be
/// generated from it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VarMeta {
    pub name: VarName,
    pub kind: VarKind,
    #[serde(rename = "type")]
    pub ty: VarType,
    /// Display unit, e.g. `"°C"`, `"s"`, `""`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Inclusive range for `Float`/`Int` (after setpoint clamping).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    pub default: Value,
    /// Writable through the API / UI (`ReactorControl::set_variable`).
    pub writable: bool,
    /// Included in sample records.
    pub record: bool,
    /// Saved in checkpoints and restored on resume.
    pub persist: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<VarRole>,
    /// Current owner.
    pub owner: Owner,
    /// Human-readable description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Short display name ("OD target"); the UI falls back to the variable's
    /// own name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Grouping within a script's panel ("Pumps", "FP 1").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Kept out of the main controls (internal values such as counters).
    #[serde(default, skip_serializing_if = "is_false")]
    pub advanced: bool,
    /// The allowed values of a `String` or `Int` variable (empty: any).
    /// Enforced on every write, the declared default included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<Value>,
    /// Step of a numeric input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    /// Number of decimals shown when a number is displayed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precision: Option<u32>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl VarMeta {
    /// Why `value` is not acceptable for this variable's range or choices, in
    /// words a user can read ("must be between 6 and 3600 s"), or `None`.
    /// Does not check the type.
    pub fn violation(&self, value: &Value) -> Option<String> {
        if !self.choices.is_empty() && !self.choices.contains(value) {
            return Some(choices_text(&self.choices));
        }
        let x = value.as_f64()?;
        let below = self.min.is_some_and(|m| x < m);
        let above = self.max.is_some_and(|m| x > m);
        (below || above).then(|| range_text(self.min, self.max, self.unit.as_deref()))
    }
}

/// `"must be between 6 and 3600 s"`, `"must be at least 0 °C"`,
/// `"must be at most 35 °C"` (the unit is left out when unknown or empty).
pub fn range_text(min: Option<f64>, max: Option<f64>, unit: Option<&str>) -> String {
    let u = match unit {
        Some(u) if !u.is_empty() => format!(" {u}"),
        _ => String::new(),
    };
    match (min, max) {
        (Some(a), Some(b)) => format!("must be between {a} and {b}{u}"),
        (Some(a), None) => format!("must be at least {a}{u}"),
        (None, Some(b)) => format!("must be at most {b}{u}"),
        (None, None) => "is out of range".to_string(),
    }
}

/// `"must be one of: turbidostat, chemostat, off"`.
pub fn choices_text(choices: &[Value]) -> String {
    let list: Vec<String> = choices
        .iter()
        .map(|c| match c {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .collect();
    format!("must be one of: {}", list.join(", "))
}

impl VarType {
    /// For messages: "a number", "a whole number", "true or false", "text".
    pub fn phrase(self) -> &'static str {
        match self {
            VarType::Float => "a number",
            VarType::Int => "a whole number",
            VarType::Bool => "true or false",
            VarType::String => "text",
        }
    }
}

/// One variable with its value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VarEntry {
    pub meta: VarMeta,
    pub value: Value,
    /// Last write (reactor wall clock); `None` = still the default.
    pub updated: Option<EpochMs>,
}

/// A consistent snapshot of the whole store, taken under one short lock.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VarSnapshot {
    /// Incremented on every store write; lets pollers skip unchanged
    /// snapshots.
    pub version: u64,
    pub taken_at: EpochMs,
    /// Sorted by name.
    pub vars: Vec<VarEntry>,
}

impl VarSnapshot {
    /// The value of `name`, if present.
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.vars.iter().find(|e| e.meta.name.as_str() == name).map(|e| &e.value)
    }

    /// All values as a map.
    pub fn values(&self) -> BTreeMap<VarName, Value> {
        self.vars.iter().map(|e| (e.meta.name.clone(), e.value.clone())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn var_names() {
        let v = VarName::new("thermostat.target").unwrap();
        assert_eq!((v.namespace(), v.name()), ("thermostat", "target"));
        assert!(VarName::new("led_a.level").is_ok());
        for bad in ["heater", "a.b.c", "Heater.duty", ".x", "x.", "1a.b"] {
            assert!(VarName::new(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn values_untagged() {
        let v: Vec<Value> = serde_json::from_str(r#"[true, 3, 0.5, "x"]"#).unwrap();
        assert_eq!(v, vec![Value::Bool(true), Value::Int(3), Value::Float(0.5), Value::String("x".into())]);
        assert_eq!(serde_json::to_string(&Value::Float(1.0)).unwrap(), "1.0");
    }

    #[test]
    fn owner_strings() {
        for o in [Owner::Runtime, Owner::None, Owner::Manual(ManualSession::new("s-1").unwrap()), Owner::Script("cycle".into())] {
            let j = serde_json::to_string(&o).unwrap();
            assert_eq!(serde_json::from_str::<Owner>(&j).unwrap(), o);
        }
        assert_eq!(Owner::Script("cycle".into()).to_string(), "script:cycle");
    }
}
