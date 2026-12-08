//! The legacy mapping against the **real** scripts: `legacy_map.rs` names
//! variables of `scripts/std/*.rhai` and of the raw resources. This test loads
//! the real scripts with the real script host and checks that every variable
//! the mapping references exists, has a compatible type and is writable where
//! the adapter writes it, so renaming a variable in a script (or in the
//! standard variables) fails the build here and not silently in the UI.

mod common;

use std::collections::BTreeMap;

use chibio_api::vars::{Value, VarMeta};
use chibio_web::legacy_map as map;
use common::stdvars::*;

fn all_metas() -> BTreeMap<String, VarMeta> {
    let mut m: BTreeMap<String, VarMeta> = standard().into_iter().map(|v| (v.name.to_string(), v)).collect();
    for d in all_decls().values() {
        for v in &d.vars {
            m.insert(v.name.to_string(), v.clone());
        }
    }
    m
}

#[test]
fn every_referenced_variable_exists_with_a_compatible_type() {
    let metas = all_metas();
    let refs = map::refs();
    assert!(refs.len() > 100, "only {} references", refs.len());
    let mut problems = vec![];
    for r in &refs {
        let Some(m) = metas.get(&r.name) else {
            problems.push(format!("{} ({}): no such variable", r.name, r.why));
            continue;
        };
        if !r.ty.accepts(m.ty, r.write) {
            problems.push(format!("{} ({}): the adapter assumes {:?}, the variable is {:?}", r.name, r.why, r.ty, m.ty));
        }
        if r.write && !m.writable {
            problems.push(format!("{} ({}): written by the adapter but not writable ({:?})", r.name, r.why, m.kind));
        }
    }
    assert!(problems.is_empty(), "legacy_map.rs does not match the scripts:\n{}", problems.join("\n"));
}

#[test]
fn item_ranges_fit_the_variables() {
    let metas = all_metas();
    for it in map::ITEMS {
        let mut vars = vec![it.var];
        if let Some(a) = &it.alt {
            vars.push(a.var);
        }
        for v in vars.into_iter().filter(|v| !v.is_empty()) {
            let m = &metas[v];
            let (lo, hi) = (m.min.unwrap_or(f64::MIN), m.max.unwrap_or(f64::MAX));
            assert!(it.min >= lo && it.max <= hi, "{}: the item range [{}, {}] exceeds {v} [{lo}, {hi}]", it.name, it.min, it.max);
            assert!((it.min..=it.max).contains(&it.default), "{}: default outside its range", it.name);
        }
    }
}

#[test]
fn on_values_are_values_the_scripts_understand() {
    let metas = all_metas();
    // `cycle.mode`: "turbidostat" is the default (so a fresh run is ON) and the cycle
    // script switches on exactly these strings.
    assert_eq!(metas["cycle.mode"].default, Value::String("turbidostat".into()));
    // `default_on` (shown before the scripts are loaded) is what the script default says.
    for it in map::ITEMS {
        let specs = std::iter::once(it.on).chain(it.alt.map(|a| a.on));
        for spec in specs {
            if let map::OnSpec::Var { var, on, off, default_on } = spec {
                let d = &metas[var].default;
                assert!(on.matches(d) || off.matches(d), "{var}: default {d:?} is neither the on nor the off value");
                assert_eq!(on.matches(d), default_on, "{}: default_on does not match the default of {var}", it.name);
            }
        }
    }
    let cycle = library_source("std/cycle.rhai");
    for word in ["turbidostat", "chemostat", "off"] {
        assert!(cycle.contains(&format!("\"{word}\"")), "cycle.rhai does not mention mode {word:?}");
    }
    // The light script drives exactly the LEDs the adapter offers.
    let light = library_source("std/light.rhai");
    for led in map::LIGHT_LEDS {
        assert!(light.contains(&format!("\"{led}\" =>")), "light.rhai does not know {led}");
    }
    // FP defaults of the options are the legacy defaults of the adapter's fallback.
    for (n, led, e1, e2) in [(1, "LEDB", "nm510", "nm550"), (2, "LEDD", "nm583", "nm620"), (3, "LEDE", "nm620", "nm670")] {
        for (field, want) in [("led", led), ("base_band", "CLEAR"), ("emit1_band", e1), ("emit2_band", e2)] {
            assert_eq!(metas[&map::fp_var(n, field)].default, Value::String(want.into()), "fp{n}_{field}");
        }
        assert_eq!(metas[&map::fp_var(n, "gain")].default, Value::Int(10));
        assert_eq!(metas[&map::fp_var(n, "enabled")].default, Value::Bool(false));
    }
}

#[test]
fn library_paths_and_script_combinations() {
    for (name, path) in STD_SCRIPTS {
        assert_eq!(map::library_path(name), *path, "{name}");
    }
    // The configurations the adapter builds: standard + light, standard + one custom program.
    assert!(validate(&config_of(&["thermostat", "cycle", "light"])).is_ok());
    for c in map::CUSTOMS {
        assert!(validate(&config_of(&["thermostat", "cycle", c.script])).is_ok(), "{}", c.program);
    }
    // Ownership conflicts the real host reports (the adapter passes them to the UI).
    assert!(validate(&config_of(&["thermostat", "cycle", "light", "c1"])).is_err(), "light and c1 both own led_d");
    assert!(validate(&config_of(&["thermostat", "cycle", "c2", "c3"])).is_err(), "c2 and c3 both own uv");
    // `light` and `c1..c6` read the cycle's exports, so every program needs it.
    for c in map::CUSTOMS {
        assert!(library_source(&map::library_path(c.script)).contains("cycle."), "{} does not use the cycle", c.program);
    }
}

#[test]
fn history_columns_are_recorded_by_the_scripts() {
    // `history()` returns the keys of `sample` records: `record`-flagged variables, and the
    // cycle's `record(#{..})` rows (`cycle.<key>`). A column must be one of them.
    let metas = all_metas();
    let cycle = library_source("std/cycle.rhai");
    for (obj, key, var) in map::record_columns() {
        let k = var.strip_prefix("cycle.").unwrap_or("");
        // The key appears in the cycle's `record_cycle` / `add_fp_fields` rows.
        let in_row = !k.is_empty()
            && (cycle.contains(&format!("row.{k} ="))
                || cycle.contains(&format!("{k}: "))
                || (k.starts_with("temp_") && cycle.contains("row[\"temp_\" + k]"))
                || (k.starts_with("fp") && cycle.contains("row[p + s]") && cycle.contains("[\"base\", \"emit1\", \"emit2\"]")));
        if map::is_record_row_key(&var) {
            assert!(!metas.contains_key(&var), "{var} is a variable now: drop it from is_record_row_key");
            assert!(in_row, "{obj}.{key} <- {var}: the cycle does not record that key");
        } else {
            let m = &metas[&var];
            assert!(m.record || in_row, "{obj}.{key} <- {var} is neither record-flagged nor in the cycle's record rows");
        }
    }
}
