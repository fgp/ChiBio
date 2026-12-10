//! # chibio-api — the Phase 1 contracts of Chi.Bio OS
//!
//! Shared types and traits that every other crate builds on
//! (docs/REFACTORING.md §9, WP 1.1). This crate merges the plan's
//! `chibio-types` and `chibio-hal-api` and also holds the service traits, so
//! parallel work packages depend on one crate. It contains **no
//! implementations** of the traits (only constructors, validation and small
//! pure helpers that pin formats).
//!
//! | Module | Contents | Spec |
//! |---|---|---|
//! | [`ids`] | `DeviceId`, `Slot`, `Output`, `Led`, `PumpId`, `Direction`, `Resource`, `Band`, `LeaseId` | REFACTORING §3.3, §3.8 |
//! | [`hal`] | HAL DTOs, `HalError`, `HalConfig`, traits `Controller`, `Reactor`, `HalAdmin` | §5.2, docs/SAFETY.md |
//! | [`fault`] | simulator-only fault injection: `FaultSpec`, `Schedule`, `SimSnapshot` | docs/FAULT-TEST-PLAN.md §4.1 |
//! | [`backend`] | `Backend` / `SlotBackend`: what real hardware and the simulator provide to `chibio-hal-core` | §5.2.8 |
//! | [`safety`] | `SafetyConfig` (profiles `test` (default) and `production`), legacy constants, heater lock | §5.2.3a, docs/SAFETY.md |
//! | [`vars`] | variable names, values, metadata, owners, snapshots | §5.4.1, docs/SCRIPTING.md |
//! | [`control`] | `ReactorControl`, `ControlService`, their DTOs, `ControlError` | §5.3, §5.4.9 |
//! | [`data`] | records, checkpoint, experiment metadata | §5.4.8, §5.4.11, docs/STATE.md |
//! | [`time`] | `ClockTrust`, `TimeStatus`, folder timestamps | §5.5 |
//!
//! Time values come from [`chibio_clock`] (re-exported as [`clock`]).
//!
//! Changes to this crate need the user's sign-off (CLAUDE.md).

/// Implements `Serialize`/`Deserialize` through `Display`/`FromStr`.
macro_rules! string_serde {
    ($t:ty) => {
        impl serde::Serialize for $t {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.collect_str(self)
            }
        }
        impl<'de> serde::Deserialize<'de> for $t {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
                s.parse::<$t>().map_err(serde::de::Error::custom)
            }
        }
    };
}

pub mod backend;
pub mod control;
pub mod data;
pub mod error;
pub mod fault;
pub mod hal;
pub mod ids;
pub mod safety;
pub mod serde_util;
pub mod time;
pub mod vars;

pub use chibio_clock as clock;
pub use chibio_clock::EpochMs;

pub use error::ParseError;
pub use ids::{Band, DeviceId, Direction, LeaseId, Led, ManualSession, Output, PumpId, Resource, Slot};

/// Namespaces defined by the runtime (raw resources, sensors, info, the
/// script's own `state`). A script may not use one of these as its name
/// (docs/SCRIPTING.md "Namespaces").
pub const RESERVED_NAMESPACES: &[&str] = &[
    "heater", "stir", "uv", "laser", "led_a", "led_b", "led_c", "led_d", "led_e", "led_f", "led_g", "led_h", "led_i",
    "led_v", "pump1", "pump2", "pump3", "pump4", "temp", "od", "device", "state", "persist", "ev", "manual", "runtime", "hal",
    "global", "experiment",
];

/// Raw resource namespaces that scripts can `own`, with the HAL resources
/// they map to (docs/SCRIPTING.md "Raw variables"). `led_v` is virtual and
/// requires owning `led_b` and `led_i` as well.
pub const RAW_RESOURCES: &[(&str, &[Resource])] = {
    use ids::{Led::*, Output::*, PumpId::*, Resource::*};
    &[
        ("heater", &[Output(Heat)]),
        ("stir", &[Output(Stir)]),
        ("uv", &[Output(Uv)]),
        ("laser", &[Output(Laser650)]),
        ("led_a", &[Output(Led(A))]),
        ("led_b", &[Output(Led(B))]),
        ("led_c", &[Output(Led(C))]),
        ("led_d", &[Output(Led(D))]),
        ("led_e", &[Output(Led(E))]),
        ("led_f", &[Output(Led(F))]),
        ("led_g", &[Output(Led(G))]),
        ("led_h", &[Output(Led(H))]),
        ("led_i", &[Output(Led(I))]),
        ("led_v", &[]),
        ("pump1", &[Pump(P1)]),
        ("pump2", &[Pump(P2)]),
        ("pump3", &[Pump(P3)]),
        ("pump4", &[Pump(P4)]),
    ]
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_resources_are_reserved_and_cover_all_hal_resources() {
        for (ns, _) in RAW_RESOURCES {
            assert!(RESERVED_NAMESPACES.contains(ns), "{ns}");
            assert!(vars::is_identifier(ns));
        }
        let mut covered: Vec<Resource> = RAW_RESOURCES.iter().flat_map(|(_, r)| r.iter().copied()).collect();
        covered.sort();
        let mut all: Vec<Resource> = Resource::all().collect();
        all.sort();
        assert_eq!(covered, all);
        assert!(!data::is_valid_script_name("heater"));
        assert!(data::is_valid_script_name("thermostat"));
    }
}
