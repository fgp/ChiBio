//! Tests of the standard script library `scripts/std/`:
//!
//! 1. **Characterisation**: the control laws of the scripts (the
//!    thermostat's handler, `regulate_od`, `zigzag_step`) are called through
//!    the runtime's engine and compared with the legacy vectors in
//!    `tests/fixtures/vectors/*.json`.
//! 2. **Unit checks** of the custom programs' pure functions and loading of
//!    every script (also in the standard combinations).
//! 3. **Simulation**: scripts → store → adapters → `HalCore<SimBackend>` on a
//!    `VirtualClock`.

use std::collections::HashSet;

use chibio_api::hal::{Controller, HalConfig};
use chibio_api::backend::PumpDrive;
use chibio_api::ids::{Led, Output, PumpId, Slot};
use chibio_hal_core::{HalCore, HalCoreOptions};
use chibio_sim::{PhysicsParams, ReactorConfig, SimBackend, SimBuilder};
use rhai::{CallFnOptions, Dynamic};
use serde_json::{Value as J, json};

use super::*;
use crate::runtime::convert::{dynamic_to_json, json_to_dynamic};
use crate::runtime::engine::{Compiled, load};
use crate::runtime::Env;

const THERMOSTAT: &str = include_str!("../../../../../scripts/std/thermostat.rhai");
const CYCLE: &str = include_str!("../../../../../scripts/std/cycle.rhai");
const LIGHT: &str = include_str!("../../../../../scripts/std/light.rhai");
const ODCAL: &str = include_str!("../../../../../scripts/std/od_calibration.rhai");
const LEGACY_CONTROL: &str = include_str!("../../../../../scripts/std/legacy_control.rhai");
const C1: &str = include_str!("../../../../../scripts/std/custom/c1.rhai");
const C2: &str = include_str!("../../../../../scripts/std/custom/c2.rhai");
const C3: &str = include_str!("../../../../../scripts/std/custom/c3.rhai");
const C4: &str = include_str!("../../../../../scripts/std/custom/c4.rhai");
const C5: &str = include_str!("../../../../../scripts/std/custom/c5.rhai");
const C6: &str = include_str!("../../../../../scripts/std/custom/c6.rhai");

const ALL: &[(&str, &str)] = &[
    ("thermostat", THERMOSTAT),
    ("cycle", CYCLE),
    ("light", LIGHT),
    ("od_calibration", ODCAL),
    ("legacy_control", LEGACY_CONTROL),
    ("c1", C1),
    ("c2", C2),
    ("c3", C3),
    ("c4", C4),
    ("c5", C5),
    ("c6", C6),
];

fn src(name: &str) -> &'static str {
    ALL.iter().find(|(n, _)| *n == name).unwrap().1
}

// ---------------------------------------------------------------------------
// Calling pure functions through the runtime's engine
// ---------------------------------------------------------------------------

struct Pure {
    c: Compiled,
}

impl Pure {
    fn new(name: &str) -> Pure {
        let clock = VirtualClock::new(EpochMs(1_800_000_000_000));
        let cd: Arc<dyn Clock> = clock.clone();
        let store = Store::new(cd.clone(), &SafetyConfig::default());
        let env = Env::new(RuntimeEnv::new(store, cd, HealthRegistry::new()));
        let mut ns: HashSet<String> = HashSet::new();
        for n in ["hw", "cycle", "thermostat", "light", "od_calibration"] {
            ns.insert(n.into());
        }
        let c = load(name, src(name), &env, &Arc::new(ns))
            .unwrap_or_else(|e| panic!("loading {name}: {e}"));
        Pure { c }
    }

    fn try_call(&mut self, f: &str, arg: &J) -> Result<J, String> {
        self.c.ctx.begin_run("test", 0.0); // fresh time limit
        let opts = CallFnOptions::new().eval_ast(true).rewind_scope(true);
        let r = self.c.engine.call_fn_with_options::<Dynamic>(
            opts,
            &mut self.c.scope,
            &self.c.run_ast,
            f,
            (json_to_dynamic(arg),),
        );
        match r {
            Ok(d) => Ok(dynamic_to_json(&d, "result").unwrap()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn call(&mut self, f: &str, arg: &J) -> J {
        self.try_call(f, arg)
            .unwrap_or_else(|e| panic!("{f}({arg}): {e}"))
    }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-12 + 1e-12 * b.abs()
}

fn vectors(name: &str) -> J {
    let p = format!(
        "{}/../../tests/fixtures/vectors/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{p}: {e}")))
        .unwrap()
}

/// Compares `got[gk]` with `want[wk]` (numbers within tolerance).
fn cmp(errs: &mut Vec<String>, ctx: &str, what: &str, got: &J, want: &J) {
    match (got.as_f64(), want.as_f64()) {
        (Some(g), Some(w)) if close(g, w) => {}
        _ => errs.push(format!("{ctx}: {what}: got {got}, legacy {want}")),
    }
}

fn last(v: &J) -> J {
    v.as_array().and_then(|a| a.last().cloned()).unwrap_or(J::Null)
}

// ---- mapping of the legacy inputs to the ported functions ----

fn regulate_input(inp: &J) -> J {
    let g = |k: &str| inp[k].clone();
    let time = inp["time.record"].as_array().unwrap();
    let dt = if time.len() >= 2 {
        json!(time[time.len() - 1].as_f64().unwrap() - time[time.len() - 2].as_f64().unwrap())
    } else {
        J::Null
    };
    json!({
        "cycles": g("Experiment.cycles"), "od": g("OD.current"), "od_target": g("OD.target"),
        "volume": g("Volume.target"), "dt": dt, "od_prev": last(&inp["OD.record"]),
        "integral": g("OD.Integral"), "integral2": g("OD.Integral2"),
        "p1_hist": g("Pump1.record"),
        "chemostat": inp["Chemostat.ON"] == json!(1), "chemostat_p1": g("Chemostat.p1"),
        "zigzag": inp["Zigzag.ON"] == json!(1), "zig": g("Zigzag.Zig"),
        "zz_target": g("Zigzag.target"), "zz_switch": g("Zigzag.SwitchPoint"),
        "growth": g("GrowthRate.current"),
        "rate_dt": 60.0, // legacy: a fixed 60 per hour
        "dir1": g("Pump1.direction"), "dir2": g("Pump2.direction"),
    })
}

/// Replays one `regulate_od*.json` file; returns the number of compared steps.
fn replay_regulate(file: &str) -> usize {
    let v = vectors(file);
    let mut s = Pure::new("cycle");
    let mut errs = Vec::new();
    let mut steps = 0;
    for case in v["cases"].as_array().unwrap() {
        let cname = case["name"].as_str().unwrap();
        for (k, st) in case["steps"].as_array().unwrap().iter().enumerate() {
            let ctx = format!("{file}/{cname}[{k}]");
            let inp = &st["input"];
            let want = &st["output"];
            let r = s.call("regulate_od", &regulate_input(inp));
            steps += 1;
            if !want["exception"].is_null() {
                // Legacy crashed: the port must not, and must be safe.
                match cname {
                    "volume_zero" => {
                        // ZeroDivisionError in legacy; port: pump1 stays 0, warns.
                        assert!(!r["warning"].is_null(), "{ctx}");
                        assert_eq!(r["p1"].as_f64(), Some(0.0), "{ctx}");
                    }
                    "pastpumping_short_record" => {
                        // IndexError in legacy (cycles > 15, record of 5);
                        // port: sums the available entries. All zero here,
                        // so both pumps stop.
                        assert_eq!(r["p1"].as_f64(), Some(0.0), "{ctx}: {r}");
                        assert_eq!(r["p2"].as_f64(), Some(0.0), "{ctx}: {r}");
                    }
                    other => panic!("{ctx}: unexpected legacy exception in case {other}"),
                }
                continue;
            }
            cmp(&mut errs, &ctx, "Pump1.target", &r["p1"], &want["Pump1.target"]);
            if want["Pump2.target"].as_f64().is_some_and(|p| p.abs() > 1.0) {
                // Intended deviation: pump2 is clamped to [-1, 1] (legacy
                // 4 * 0.5 + 0.07 = 2.07 for a chemostat rate of 0.5).
                let w = want["Pump2.target"].as_f64().unwrap();
                cmp(&mut errs, &ctx, "Pump2.target (clamped)", &r["p2"], &json!(w.clamp(-1.0, 1.0)));
            } else {
                cmp(&mut errs, &ctx, "Pump2.target", &r["p2"], &want["Pump2.target"]);
            }
            cmp(&mut errs, &ctx, "OD.Integral", &r["integral"], &want["OD.Integral"]);
            cmp(&mut errs, &ctx, "OD.Integral2", &r["integral2"], &want["OD.Integral2"]);
            cmp(&mut errs, &ctx, "OD.target", &r["od_target"], &want["OD.target"]);
            cmp(&mut errs, &ctx, "Zigzag.target", &r["zz_target"], &want["Zigzag.target"]);
            cmp(&mut errs, &ctx, "Zigzag.SwitchPoint", &r["zz_switch"], &want["Zigzag.SwitchPoint"]);
            cmp(&mut errs, &ctx, "GrowthRate.current", &r["growth"], &want["GrowthRate.current"]);
            // The legacy terminal warning ("fewer than two timepoints") is
            // the port's `warning`.
            let legacy_warn = !want["terminal"].as_array().unwrap().is_empty();
            if legacy_warn != !r["warning"].is_null() {
                errs.push(format!("{ctx}: warning: got {}, legacy terminal {}", r["warning"], want["terminal"]));
            }
        }
    }
    assert!(errs.is_empty(), "{} mismatches:\n{}", errs.len(), errs.join("\n"));
    steps
}

#[test]
fn regulate_od_matches_legacy_vectors() {
    assert_eq!(replay_regulate("regulate_od"), 94);
}

#[test]
fn regulate_od_matches_legacy_random_closed_loop_vectors() {
    assert_eq!(replay_regulate("regulate_od_random"), 300);
}

#[test]
fn zigzag_matches_legacy_vectors() {
    let v = vectors("zigzag");
    let mut s = Pure::new("cycle");
    let mut errs = Vec::new();
    let mut steps = 0;
    for case in v["cases"].as_array().unwrap() {
        let cname = case["name"].as_str().unwrap();
        for (k, st) in case["steps"].as_array().unwrap().iter().enumerate() {
            let ctx = format!("zigzag/{cname}[{k}]");
            let (inp, want) = (&st["input"], &st["output"]);
            assert!(want["exception"].is_null(), "{ctx}");
            let r = s.call(
                "zigzag_step",
                &json!({
                    "cycles": inp["Experiment.cycles"], "od": inp["OD.current"],
                    "centre": inp["OD.target"], "last": last(&inp["OD.record"]),
                    "zig": inp["Zigzag.Zig"], "target": inp["Zigzag.target"],
                    "sw": inp["Zigzag.SwitchPoint"], "growth": inp["GrowthRate.current"],
                    "rate_dt": 60.0,
                }),
            );
            steps += 1;
            cmp(&mut errs, &ctx, "OD.target", &r["od_target"], &want["OD.target"]);
            cmp(&mut errs, &ctx, "Zigzag.target", &r["target"], &want["Zigzag.target"]);
            cmp(&mut errs, &ctx, "Zigzag.SwitchPoint", &r["sw"], &want["Zigzag.SwitchPoint"]);
            cmp(&mut errs, &ctx, "GrowthRate.current", &r["growth"], &want["GrowthRate.current"]);
        }
    }
    assert!(errs.is_empty(), "{} mismatches:\n{}", errs.len(), errs.join("\n"));
    assert_eq!(steps, 219);
}

#[test]
fn zigzag_growth_estimate_scales_with_dt_and_skips_when_unknown() {
    let mut s = Pure::new("cycle");
    let base = json!({"cycles": 10, "od": 0.5, "centre": 0.5, "last": 0.45, "zig": 0.04,
                      "target": 5.0, "sw": 1, "growth": 1.0, "rate_dt": 60.0});
    let a = s.call("zigzag_step", &base)["growth"].as_f64().unwrap();
    let mut b = base.clone();
    b["rate_dt"] = json!(120.0);
    let b = s.call("zigzag_step", &b)["growth"].as_f64().unwrap();
    let mut c = base.clone();
    c["rate_dt"] = J::Null;
    let c = s.call("zigzag_step", &c)["growth"].as_f64().unwrap();
    let d = (0.5f64.ln() - 0.45f64.ln()) * 60.0;
    assert!(close(a, 0.95 + 0.05 * d));
    assert!(close(b, 0.95 + 0.05 * d / 2.0));
    assert_eq!(c, 1.0); // skipped: dt unknown / a large gap
}

// ---------------------------------------------------------------------------
// The thermostat script itself on the mock reactor: one control run per step,
// the IR and external temperature set per run.
// ---------------------------------------------------------------------------

struct Rig {
    h: H,
    runs: u32,
    external: f64,
}

impl Rig {
    /// `integral` / `last_target`: the persisted controller state before the
    /// first run (the declared defaults of the script are replaced). The
    /// target is 30 unless changed.
    fn new(integral: f64, last_target: f64) -> Rig {
        let h = harness_full(Limits::default(), true, |rec, _| rec, SafetyConfig::default());
        let code = THERMOSTAT
            .replace("persist.integral = 0.0;", &format!("persist.integral = {integral:?};"))
            .replace("persist.last_target = -1.0;", &format!("persist.last_target = {last_target:?};"));
        assert!(code != THERMOSTAT || (integral == 0.0 && last_target == -1.0));
        h.load(&[("thermostat", &code)]).unwrap();
        h.host.start(StartOptions::default()).unwrap();
        let r = Rig { h, runs: 0, external: 24.0 };
        assert!(r.api("thermostat.target", 30.0));
        r
    }

    /// Writes an option / export through the API; false if it is rejected.
    fn api(&self, name: &str, v: f64) -> bool {
        crate::adapters::testutil::api_write(&self.h.store, name, Value::Float(v)).is_ok()
    }

    /// One control run with the IR reading `ir` (None: no answer): the first
    /// at the activation, the others 30 s later. Returns `thermalized`.
    fn step(&mut self, ir: Option<f64>) -> bool {
        self.step_g(ir, false)
    }

    /// Like `step`; `glitch`: the HAL's glitch filter replaced the reading
    /// (`ir` is then the previous good value).
    fn step_g(&mut self, ir: Option<f64>, glitch: bool) -> bool {
        self.h.reactor.set_temps(chibio_api::hal::Temperatures {
            internal: Some(25.0),
            external: Some(self.external),
            ir,
            ir_glitch: glitch,
        });
        if self.runs == 0 {
            self.h.activate("thermostat");
        } else {
            self.h.adv(30.0);
        }
        self.runs += 1;
        self.thermalized()
    }

    fn thermalized(&self) -> bool {
        self.h.get("thermostat.thermalized") == Value::Bool(true)
    }
    fn duty(&self) -> f64 {
        self.h.f("hw.heater.duty")
    }
    fn mem(&self, key: &str) -> f64 {
        self.h.state("thermostat")[key].as_f64().unwrap()
    }
    /// Consecutive runs without a usable reading.
    fn faults(&self) -> f64 {
        self.mem("faults")
    }
}

/// Replays the legacy vectors (tests/fixtures/vectors/thermostat.json)
/// through the handler: one run from the persisted integral / last target.
/// Steps that the handler cannot be given are counted, with the reason:
/// a control period other than 30 s (the period is a constant), a pump factor
/// range (the API rejects it). `Heat.ON` is not compared: the handler writes
/// the duty only (the HAL derives the switch).
#[test]
fn thermostat_matches_legacy_vectors() {
    let v = vectors("thermostat");
    let mut errs = Vec::new();
    let (mut steps, mut skipped) = (0, std::collections::BTreeMap::<&str, u32>::new());
    // These cases test the legacy thread supersede / stop logic, which the
    // runtime replaces (docs: thermostat.rhai header).
    let skip = ["thermostat_off_at_entry", "switched_off_during_sleep", "superseded_during_sleep"];
    for case in v["cases"].as_array().unwrap() {
        let cname = case["name"].as_str().unwrap();
        if skip.contains(&cname) {
            continue;
        }
        for (k, st) in case["steps"].as_array().unwrap().iter().enumerate() {
            let ctx = format!("thermostat/{cname}[{k}]");
            let (i, want) = (&st["input"], &st["output"]);
            assert!(want["exception"].is_null(), "{ctx}");
            let f = |k: &str| i[k].as_f64().unwrap();
            let (ir, ext) = (f("ir_measurement"), f("ThermometerExternal.current"));
            let pumping = f("Pump1.target") * f("Pump1.ON") * f("OD.ON");
            if f("Thermostat.cycleTime") != 30.0 {
                *skipped.entry("cycleTime != 30 s").or_default() += 1;
                continue;
            }
            let mut r = Rig::new(f("Thermostat.Integral"), f("Thermostat.last"));
            r.external = ext;
            if !r.api("thermostat.target", f("Thermostat.target")) {
                *skipped.entry("target rejected (cap)").or_default() += 1;
                continue;
            }
            if !r.api("hw.pump1.rate", pumping) {
                *skipped.entry("hw.pump1.rate rejected").or_default() += 1;
                continue;
            }
            r.step(Some(ir));
            assert_eq!(r.faults(), 0.0, "{ctx}: the reading was taken as unusable");
            steps += 1;
            cmp(&mut errs, &ctx, "Heat.target", &json!(r.duty()), &want["Heat.target"]);
            cmp(&mut errs, &ctx, "Thermostat.Integral", &json!(r.mem("integral")), &want["Thermostat.Integral"]);
            cmp(&mut errs, &ctx, "Thermostat.last", &json!(r.mem("last_target")), &want["Thermostat.last"]);
        }
    }
    assert!(errs.is_empty(), "{} mismatches:\n{}", errs.len(), errs.join("\n"));
    assert_eq!((steps, skipped), (304 - 2, [("cycleTime != 30 s", 2)].into_iter().collect()));
}

#[test]
fn thermostat_blind_runs_and_usable_readings() {
    // A reading is usable if present and not a glitch; any value is (the
    // HAL filters the glitches, the legacy rule). `faults` counts the
    // consecutive blind runs.
    let mut r = Rig::new(0.0, -1.0);
    r.step(Some(34.0));
    assert_eq!(r.faults(), 0.0);
    r.step(None); // no answer
    assert_eq!(r.faults(), 1.0);
    r.step_g(Some(34.0), true); // glitch: the previous value, flagged
    assert_eq!(r.faults(), 2.0);
    r.step(Some(-1.0)); // far from the last one, but a real reading
    assert_eq!(r.faults(), 0.0);
    r.step(Some(60.0));
    assert_eq!(r.faults(), 0.0);
    // A glitch or a missing reading at the very first run: blind, duty 0.
    let mut r = Rig::new(0.5, 30.0);
    r.step_g(Some(30.0), true);
    assert_eq!((r.faults(), r.duty(), r.mem("integral")), (1.0, 0.0, 0.5));
    let mut r = Rig::new(0.0, -1.0);
    r.step(None);
    assert_eq!((r.faults(), r.duty()), (1.0, 0.0));

    // Flying blind: P and MPC dropped, the duty is the integral, which
    // decays by 0.02 per run (also with pumping and a large IR - external).
    let blind = |integral: f64, external: f64, pump: f64| {
        let mut r = Rig::new(integral, 30.0);
        r.external = external;
        assert!(r.api("hw.pump1.rate", pump));
        r.step(Some(30.0)); // e = 0: the integral is unchanged
        let first = (r.duty(), r.mem("integral"));
        r.step(None);
        (first, r.duty(), r.mem("integral"))
    };
    let (_, d, i) = blind(0.05, 0.0, 0.0);
    assert!(close(d, 0.03) && close(i, 0.03), "{d} {i}");
    let (_, d, i) = blind(0.01, 0.0, 0.0);
    assert!(close(d, 0.0) && close(i, 0.0), "{d} {i}");
    let (first, d, _) = blind(0.1, 26.0, 0.02);
    assert!(close(first.0, 0.1 + 2.5 * 4.0 * 0.02), "MPC when sighted: {first:?}");
    assert!(close(d, 0.08), "no MPC when blind: {d}");
}

/// `thermalized` (the IIR-smoothed temperature within 0.5 deg C of the
/// target for 300 s; tau 120 s), runs 30 s apart. The target is 30.
#[test]
fn thermalized_hold_time_is_respected() {
    let mut r = Rig::new(0.0, -1.0);
    // The first usable reading initialises the filter and starts the hold.
    assert!(!r.step(Some(30.1)));
    assert_eq!(r.mem("ir_smooth"), 30.1);
    for _ in 0..9 {
        assert!(!r.step(Some(30.1))); // 30 .. 270 s
    }
    assert!(r.step(Some(30.1))); // 300 s: the hold is inclusive
    assert!(r.step(Some(30.1)));
}

#[test]
fn thermalized_survives_single_outliers() {
    for outlier in [1.0, -1.0] {
        let mut r = Rig::new(0.0, -1.0);
        for _ in 0..15 {
            r.step(Some(30.0));
        }
        assert!(r.thermalized());
        // One reading 1 deg C off: a = 1 - exp(-30/120) = 0.22, smooth moves 0.22 < tol.
        assert!(r.step(Some(30.0 + outlier)), "outlier {outlier}");
        assert!((r.mem("ir_smooth") - 30.0).abs() < 0.25);
        assert!(r.step(Some(30.0)));
        // Two in a row (0.22 + 0.17 = 0.39) are still within 0.5.
        assert!(r.step(Some(30.0 + outlier)));
        assert!(r.step(Some(30.0 + outlier)));
    }
}

#[test]
fn thermalized_sustained_offset_clears_it() {
    let mut r = Rig::new(0.0, -1.0);
    for _ in 0..15 {
        r.step(Some(30.0));
    }
    assert!(r.thermalized());
    // +1 deg C for good: smooth goes 30 -> 30.22 -> 30.39 -> 30.52; the lag
    // keeps it true for two runs.
    assert!(r.step(Some(31.0)));
    assert!(r.step(Some(31.0)));
    assert!(!r.step(Some(31.0)));
    assert_eq!(r.mem("in_since"), -1.0);
    // Back at the target: false until smooth is within the tolerance again
    // and has then held for the hold time.
    let mut n = 0;
    while !r.step(Some(30.0)) {
        n += 1;
        assert!(n < 40, "never recovers");
    }
    assert!(n >= 10, "recovered after {n} runs, the hold is 10 runs");
}

#[test]
fn thermalized_after_a_target_change_needs_the_temperature_to_arrive() {
    let mut r = Rig::new(0.0, -1.0);
    for _ in 0..15 {
        r.step(Some(30.0));
    }
    assert!(r.thermalized());
    // Target 33 while the temperature is still 30: false at once, and the
    // temperature rising to 33 takes the filter's lag plus the hold.
    assert!(r.api("thermostat.target", 33.0));
    assert!(!r.step(Some(30.0)));
    let mut ir = 30.0;
    let mut first_in = None;
    for k in 0..60 {
        ir = (ir + 0.5_f64).min(33.0);
        let th = r.step(Some(ir));
        if (r.mem("ir_smooth") - 33.0).abs() <= 0.5 && first_in.is_none() {
            first_in = Some(k);
            assert!(!th, "not yet held");
        }
        if th {
            assert!(k >= first_in.unwrap() + 10, "k {k}, first {first_in:?}");
            assert!((r.mem("ir_smooth") - 33.0).abs() <= 0.5);
            return;
        }
    }
    panic!("never thermalized at the new target");
}

#[test]
fn thermalized_on_a_blind_run() {
    let mut r = Rig::new(0.0, -1.0);
    for _ in 0..15 {
        r.step(Some(30.0));
    }
    assert!(r.thermalized());
    // A blind run: false, the hold restarts, the filter is not touched.
    assert!(!r.step(None));
    assert_eq!((r.mem("ir_smooth"), r.mem("in_since")), (30.0, -1.0));
    // A glitch (the HAL's replacement value) is ignored the same way.
    assert!(!r.step_g(Some(30.0), true));
    assert_eq!((r.mem("ir_smooth"), r.faults()), (30.0, 2.0));
    // The hold restarts with the next usable reading.
    assert!(!r.step(Some(30.0)));
    for _ in 0..9 {
        assert!(!r.step(Some(30.0)));
    }
    assert!(r.step(Some(30.0)));
}

#[test]
fn regulate_od_short_pump_history_sums_what_exists() {
    // Legacy IndexError case, with a non-zero entry: the port keeps pumping.
    let mut s = Pure::new("cycle");
    let r = s.call(
        "regulate_od",
        &json!({"cycles": 17, "od": 0.4, "od_target": 0.5, "volume": 20.0, "dt": 60.0,
                "od_prev": 0.4, "integral": 0.0, "integral2": 0.0,
                "p1_hist": [0.0, 0.01, 0.0, 0.0], "chemostat": false, "chemostat_p1": 0.0,
                "zigzag": false, "zig": 0.04, "zz_target": 0.0, "zz_switch": 0,
                "growth": 0.0, "rate_dt": 60.0, "dir1": 1.0, "dir2": 1.0}),
    );
    assert!(close(r["p2"].as_f64().unwrap(), 0.07));
}

// ---------------------------------------------------------------------------
// Custom programs (pure functions; hand-computed from the legacy formulas)
// ---------------------------------------------------------------------------

#[test]
fn c1_optogenetic_controller() {
    let mut s = Pure::new("c1");
    let p = |gfp: f64, integral: f64| {
        json!({"gfp": gfp, "setpoint": 0.5, "balance": 0.4, "ki": 2.0, "kp": 3.0, "integral": integral})
    };
    // error > 0.0075: green full, red off, integral reset
    let r = s.call("c1_step", &p(0.3, 0.7));
    assert_eq!((r["green"].as_f64(), r["red"].as_f64(), r["integral"].as_f64()), (Some(1.0), Some(0.0), Some(0.0)));
    // error < -0.0075: red full, green off
    let r = s.call("c1_step", &p(0.7, 0.7));
    assert_eq!((r["green"].as_f64(), r["red"].as_f64(), r["integral"].as_f64()), (Some(0.0), Some(1.0), Some(0.0)));
    // dead band: red 1, integral += error * KI, green = balance + KP*error + integral
    let r = s.call("c1_step", &p(0.495, 0.1));
    let e = 0.005;
    assert!(close(r["integral"].as_f64().unwrap(), 0.1 + e * 2.0));
    assert!(close(r["green"].as_f64().unwrap(), 0.4 + 3.0 * e + 0.1 + e * 2.0));
    assert_eq!(r["red"].as_f64(), Some(1.0));
}

#[test]
fn c2_c3_c4_uv_programs() {
    let mut c2 = Pure::new("c2");
    let r = c2.call("c2_step", &json!({"growth": 1.5, "setpoint": 1.0, "kp": 0.005, "ki": 2e-5, "integral": -0.001}));
    // error = -0.5: integral = -0.001 - 1e-5; UV = -(0.005 * -0.5 + integral)
    assert!(close(r["integral"].as_f64().unwrap(), -0.00101));
    assert!(close(r["uv"].as_f64().unwrap(), 0.0025 + 0.00101));
    // positive integral is clamped to 0
    let r = c2.call("c2_step", &json!({"growth": 0.5, "setpoint": 1.0, "kp": 0.005, "ki": 2e-5, "integral": 0.0}));
    assert_eq!(r["integral"].as_f64(), Some(0.0));
    assert!(close(r["uv"].as_f64().unwrap(), -0.0025));

    let mut c3 = Pure::new("c3");
    let p = |growth: f64| json!({"growth": growth, "setpoint": 1.0, "kp": 0.1, "ki": 0.01, "ki2": 0.02,
                                  "integral": -0.01, "integral2": -0.02});
    // |error| = 0.2 < 0.3: both integrators move
    let r = c3.call("c3_step", &p(1.2));
    let (i1, i2) = (-0.01 + (-0.2) * 0.01, -0.02 + (-0.2) * 0.02);
    assert!(close(r["integral"].as_f64().unwrap(), i1));
    assert!(close(r["integral2"].as_f64().unwrap(), i2));
    let u = -(0.1 * -0.2 + i1 + i2);
    assert!(close(r["uv"].as_f64().unwrap(), ((50.0 * u).exp() - 1.0) / 50.0));
    // |error| = 1.0 >= 0.3: integral2 unchanged
    let r = c3.call("c3_step", &p(2.0));
    assert!(close(r["integral2"].as_f64().unwrap(), -0.02));
    // huge UV: no overflow
    let r = c3.call("c3_step", &json!({"growth": -1000.0, "setpoint": 1.0, "kp": 10.0, "ki": 0.0,
                                      "ki2": 0.0, "integral": 0.0, "integral2": 0.0}));
    assert!(r["uv"].as_f64().unwrap().is_finite());

    let mut c4 = Pure::new("c4");
    let r = c4.call("c4_step", &json!({"timept": 10.0, "rategain": 0.2}));
    assert!(close(r["uv"].as_f64().unwrap(), 0.001 * 2.0f64.exp()));
}

#[test]
fn c5_c6_dosing_schedule() {
    for (name, cap) in [("c5", None), ("c6", Some(3))] {
        let mut s = Pure::new(name);
        let step = |s: &mut Pure, t: i64, dose0: f64| {
            let cap = cap.unwrap_or(1_000_000);
            s.call("dose_step", &json!({"timept": t, "dose0": dose0, "max_iters": cap}))
        };
        assert!(step(&mut s, 0, 30.0).is_null());
        assert!(step(&mut s, 1, 30.0).is_null());
        assert!(step(&mut s, 3, 30.0).is_null());
        // t % 300 == 2: dose0 * 2^iters seconds
        let r = step(&mut s, 2, 40.0);
        assert!(close(r["dose"].as_f64().unwrap(), 40.0) && r["level"].as_f64() == Some(1.0), "{r}");
        let r = step(&mut s, 302, 40.0);
        assert!(close(r["dose"].as_f64().unwrap(), 80.0), "{r}");
        // below 30 s: 30 s at power dose / 30
        let r = step(&mut s, 2, 10.0);
        assert!(close(r["level"].as_f64().unwrap(), 1.0 / 3.0) && close(r["duration"].as_f64().unwrap(), 30.0), "{r}");
        // C6 stops doubling after 3 iterations
        let r = step(&mut s, 300 * 5 + 2, 40.0);
        let want = if cap.is_some() { 40.0 * 8.0 } else { 40.0 * 32.0 };
        assert!(close(r["dose"].as_f64().unwrap(), want), "{name}: {r}");
    }
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

#[test]
fn every_script_loads_and_the_standard_combinations_have_no_conflicts() {
    let h = harness();
    for (n, s) in ALL {
        let mut set: Vec<(&str, &str)> = vec![("cycle", CYCLE)];
        if *n != "cycle" {
            set.push((n, s));
        }
        h.load(&set).unwrap_or_else(|e| panic!("{n}: {e}"));
    }
    // standard run
    h.load(&[
        ("thermostat", THERMOSTAT),
        ("od_calibration", ODCAL),
        ("cycle", CYCLE),
        ("light", LIGHT),
    ])
    .unwrap();
    // a custom program next to the light, except c1 (shares led_d / led_f)
    h.load(&[("cycle", CYCLE), ("light", LIGHT), ("c2", C2)]).unwrap();
    // Conflicts show at activation: c1 shares led_d / led_f with the light,
    // and the whole UV family owns `uv`.
    h.load(&[("cycle", CYCLE), ("light", LIGHT), ("c1", C1), ("c2", C2), ("c3", C3)]).unwrap();
    h.host.start(StartOptions::default()).unwrap();
    h.host.activate("light").unwrap();
    assert!(h.host.activate("c1").is_err());
    h.host.activate("c2").unwrap();
    assert!(h.host.activate("c3").is_err());
    h.host.stop();
}

// ---------------------------------------------------------------------------
// Simulation: scripts → store → adapters → HalCore<SimBackend> on virtual time
// ---------------------------------------------------------------------------

struct Sim {
    clock: Arc<VirtualClock>,
    sim: SimBackend,
    _hal: HalCore<SimBackend>,
    store: Arc<Store>,
    _adt: crate::adapters::AdapterThread,
    rec: Arc<MemoryRecorder>,
    host: ScriptHost,
}

fn sim(physics: PhysicsParams, initial_od: f64, seed: u64) -> Sim {
    let clock = VirtualClock::new(EpochMs(1_800_000_000_000));
    let c: Arc<dyn Clock> = clock.clone();
    let cfg = ReactorConfig {
        initial_od,
        initial_temp_c: Some(25.0),
        physics,
        ..ReactorConfig::default()
    };
    let sim = SimBuilder::new(c.clone()).seed(seed).reactor(Slot::M0, cfg).build();
    clock.set_auto_advance(true);
    let hal = HalCore::start(
        Arc::new(sim.clone()),
        c.clone(),
        HalConfig::default(),
        HalCoreOptions {
                // The confirmation probes sleep on the clock, and these rigs
                // scan from the thread that advances virtual time (TIMING-FIX
                // review M1).
                scan_confirm_probes: 0,
                ..HalCoreOptions::default()
            },
    )
    .expect("HAL core");
    let id = hal.devices().unwrap()[0].device_id.clone();
    let reactor = hal.reactor(&id);
    let info = reactor.info().unwrap();
    let safety = hal.health().unwrap().safety;
    let store = Store::new(c.clone(), &safety);
    declare_standard(
        &store,
        &safety,
        &DeviceFacts {
            id: id.to_string(),
            slot: "M0".into(),
            led_version: 1,
            boot_epoch: info.boot_epoch as i64,
        },
    )
    .unwrap();
    let health = HealthRegistry::new();
    let ad = RawAdapters::new(
        store.clone(),
        reactor.clone(),
        c.clone(),
        health.clone(),
        AdapterConfig::from_safety(&safety),
    );
    let adt = ad.spawn();
    let rec = MemoryRecorder::new();
    let hw = Hardware::new(reactor, store.clone(), c.clone(), ad);
    let host = ScriptHost::new(
        RuntimeEnv::new(store.clone(), c, health)
            .with_hardware(hw)
            .with_recorder(rec.clone()),
    );
    clock.set_auto_advance(false);
    Sim { clock, sim, _hal: hal, store, _adt: adt, rec, host }
}

impl Sim {
    fn start(&self, scripts: &[&str], initial: &[(&str, Value)]) {
        self.start_with(scripts, initial, true);
    }

    /// `calibrated`: the experiment's OD calibration is there (`cycle` needs it).
    fn start_with(&self, scripts: &[&str], initial: &[(&str, Value)], calibrated: bool) {
        let mut names: Vec<&str> = scripts.to_vec();
        if !names.contains(&"od_calibration") {
            names.push("od_calibration"); // `cycle` reads it; stays inactive unless listed
        }
        let v: Vec<(String, String)> =
            names.iter().map(|n| (n.to_string(), src(n).to_string())).collect();
        self.host.load(&v).unwrap();
        self.host.start(StartOptions::default()).unwrap();
        // The OD calibration of the simulated blank (`od0_counts` x laser 0.5), as a user
        // would calibrate a real device (legacy OD0 = 65000 is for real optics): what a
        // finished `od_calibration` leaves behind.
        if calibrated {
            self.store
                .write("od_calibration.zero", Value::Float(20_000.0), Writer::Runtime)
                .unwrap();
            self.store
                .write("od_calibration.calibrated", Value::Bool(true), Writer::Runtime)
                .unwrap();
        }
        let mut iv = std::collections::BTreeMap::new();
        for (k, x) in initial {
            iv.insert(chibio_api::vars::VarName::new(*k).unwrap(), x.clone());
        }
        // Options are set while the scripts are inactive.
        for (k, v) in iv {
            crate::adapters::testutil::api_write(&self.store, k.as_str(), v).unwrap();
        }
        for n in scripts {
            self.host.activate(n).unwrap();
        }
    }

    fn run_for(&self, secs: f64) {
        let t = self.clock.now() + Duration::from_secs_f64(secs);
        let reached = self.clock.run_until(t);
        assert_eq!(reached, t, "simulation stalled:\n{}", self.clock.describe());
    }

    fn f(&self, name: &str) -> f64 {
        self.store.get_f64(name).unwrap()
    }

    fn assert_healthy(&self) {
        for s in self.host.status() {
            assert!(
                s.last_error.is_none(),
                "the last run of script {} failed: {:?}",
                s.name,
                s.last_error
            );
        }
        let errs = self.rec.events(chibio_api::data::events::SCRIPT_ERROR);
        assert!(errs.is_empty(), "script errors: {errs:?}");
    }

    fn finish(self) {
        self.clock.set_auto_advance(true);
        self.host.stop();
        assert_eq!(self.store.owner_of("heater"), Some(Owner::None));
    }
}

/// The standard scripts hold OD and temperature. Starts near the OD target
/// (growth from a low OD only costs simulation time) and runs 4 h; the
/// 48 h run of the whole coordinator is `coordinator::tests::standard`.
#[test]
fn standard_experiment_holds_od_and_temperature() {
    let s = sim(PhysicsParams::default(), 0.4, 11);
    s.start(
        &["thermostat", "cycle", "light"],
        &[("thermostat.target", Value::Float(34.0)), ("cycle.od_target", Value::Float(0.5))],
    );
    let mut max_temp: f64 = 0.0;
    let mut ods = Vec::new();
    let mut temps_late = Vec::new();
    let chunk = 300.0;
    let total = 4.0 * 3600.0;
    let mut t = 0.0;
    while t < total {
        s.run_for(chunk);
        t += chunk;
        let snap = s.sim.snapshot(Slot::M0).unwrap();
        max_temp = max_temp.max(snap.temp_c);
        if t > 1.5 * 3600.0 {
            temps_late.push(snap.temp_c);
        }
        if t > 1.0 * 3600.0 {
            ods.push(snap.od);
        }
        // Heating must never run away: stop the test early if it does.
        assert!(snap.temp_c < 36.0, "temperature {} at t = {t}", snap.temp_c);
    }
    s.assert_healthy();
    assert!(max_temp <= 35.5, "max temperature {max_temp}");
    let (tmin, tmax) = temps_late.iter().fold((f64::MAX, f64::MIN), |a, x| (a.0.min(*x), a.1.max(*x)));
    let mean = ods.iter().sum::<f64>() / ods.len() as f64;
    let (omin, omax) = ods.iter().fold((f64::MAX, f64::MIN), |a, x| (a.0.min(*x), a.1.max(*x)));
    eprintln!("OD mean {mean:.3} range [{omin:.3}, {omax:.3}]; temp [{tmin:.2}, {tmax:.2}]");
    assert!(tmin > 33.0 && tmax < 35.2, "regulated temperature range [{tmin}, {tmax}]");
    assert!((mean - 0.5).abs() < 0.1, "mean OD {mean}");
    assert!(omin > 0.25 && omax < 0.8, "OD range [{omin}, {omax}]");
    let st = s.host.script_state("cycle").unwrap();
    assert!(st["cycles"].as_i64().unwrap() >= 235, "{st:?}");
    assert!(s.rec.samples().len() >= 235);
    s.finish();
}

#[test]
fn light_follows_the_cycle() {
    let s = sim(PhysicsParams::default(), 0.1, 3);
    s.start(&["cycle", "light"], &[("light.led", Value::String("LEDD".into())), ("light.level", Value::Float(0.2))]);
    let led = Output::Led(Led::D);
    s.run_for(5.0);
    assert_eq!(s.sim.output_level(Slot::M0, led), Some(0.0), "off during settling");
    s.run_for(40.0); // t = 45: measurement done, light window open
    assert!((s.sim.output_level(Slot::M0, led).unwrap() - 0.2).abs() < 0.01);
    s.run_for(20.0); // t = 65: next cycle started, window closed
    assert_eq!(s.sim.output_level(Slot::M0, led), Some(0.0));
    s.assert_healthy();
    s.finish();
}

#[test]
fn chemostat_mode_pumps_at_the_set_rate() {
    let s = sim(PhysicsParams::default(), 0.3, 5);
    s.start(
        &["thermostat", "cycle"],
        &[
            ("thermostat.target", Value::Float(33.0)),
            ("cycle.mode", Value::String("chemostat".into())),
            ("cycle.chemostat_p1", Value::Float(0.01)),
        ],
    );
    // pump2 runs once per cycle as a HAL-timed run (pump_run) of
    // |p2| x hw.pump2.period (63 s): measure its on-time in each cycle.
    let on_time = |s: &Sim, secs: f64| {
        let mut on = 0.0_f64;
        for _ in 0..(secs / 0.1).round() as usize {
            s.run_for(0.1);
            if s.sim.pump_drive(Slot::M0, PumpId::P2) == Some(PumpDrive::Forward) {
                on += 0.1;
            }
        }
        on
    };
    let c1 = on_time(&s, 60.0); // cycle 1: flush with 0.25
    assert!((s.f("hw.pump1.rate") - 0.01).abs() < 1e-12);
    assert_eq!(s.f("hw.pump2.rate"), 0.0, "pump2 is driven by pump_run, not the rate");
    assert!((c1 - 0.25 * 63.0).abs() < 0.3, "cycle 1 flushes: on {c1} s");
    let c2 = on_time(&s, 60.0); // cycle 2: 4 * 0.01 + 0.07
    assert!((c2 - 0.11 * 63.0).abs() < 0.3, "cycle 2: on {c2} s");
    // The chemostat pumps in every cycle, also after cycle 15.
    s.run_for(20.0 * 60.0);
    assert!((s.f("hw.pump1.rate") - 0.01).abs() < 1e-12);
    assert!(s.sim.op_count(Slot::M0, chibio_sim::OpKind::SetPump) > 0);
    s.assert_healthy();
    s.finish();
}

#[test]
fn zigzag_dithers_od_and_estimates_the_growth_rate() {
    let s = sim(PhysicsParams::default(), 0.4, 9);
    s.start(
        &["thermostat", "cycle"],
        &[
            ("thermostat.target", Value::Float(34.0)),
            ("cycle.zigzag", Value::Bool(true)),
            ("cycle.od_target", Value::Float(0.5)),
        ],
    );
    let mut ods = Vec::new();
    for _ in 0..(6 * 6) {
        s.run_for(600.0);
        ods.push(s.sim.snapshot(Slot::M0).unwrap().od);
    }
    s.assert_healthy();
    let g = s.f("cycle.growth_rate");
    eprintln!("zigzag growth estimate {g:.3}/h; od {ods:?}");
    // The estimator is a slow filter from 0 towards the true growth rate
    // (1.2/h at 37 °C, a bit less at 34 °C): positive and plausible.
    assert!(g > 0.05 && g < 2.0, "growth estimate {g}");
    let st = s.host.script_state("cycle").unwrap();
    assert!(st["zz_switch"].as_i64().unwrap() > 0, "{st:?}");
    // OD dithers around the centre rather than running away.
    assert!(ods.iter().all(|o| *o > 0.2 && *o < 0.9), "{ods:?}");
    s.finish();
}

#[test]
fn custom_uv_program_and_dosing_run_on_top_of_the_cycle() {
    // C2: UV follows the growth-rate error (zigzag supplies the estimate).
    let s = sim(PhysicsParams::default(), 0.4, 13);
    s.start(
        &["thermostat", "cycle", "c2"],
        &[
            ("thermostat.target", Value::Float(34.0)),
            ("cycle.zigzag", Value::Bool(true)),
            ("c2.setpoint", Value::Float(0.0)),
            ("c2.kp", Value::Float(0.05)),
        ],
    );
    s.run_for(4.0 * 3600.0);
    s.assert_healthy();
    let g = s.f("cycle.growth_rate");
    let uv = s.f("c2.uv_level");
    eprintln!("C2: growth {g:.3}, uv {uv:.4}");
    assert!((0.0..=1.0).contains(&uv));
    assert!(uv > 0.0, "growth above the 0 set-point must switch UV on");
    assert_eq!(s.sim.output_level(Slot::M0, Output::Uv).map(|x| x > 0.0), Some(true));
    s.finish();

    // C5: the first cycle is time point 2 (start = 2): a 10 s dose is given
    // as 30 s at power 1/3 once pump2 is done.
    let s = sim(PhysicsParams::default(), 0.4, 14);
    s.start(
        &["cycle", "c5"],
        &[("c5.start", Value::Float(2.0)), ("c5.dose0", Value::Float(10.0))],
    );
    s.run_for(40.0); // cycle 1 done at ~12 s, pump2 wait ~16 s, poll lag <= 5 s
    let uv = s.sim.output_level(Slot::M0, Output::Uv).unwrap();
    assert!((uv - 1.0 / 3.0).abs() < 0.01, "UV level {uv}");
    s.run_for(60.0);
    assert_eq!(s.sim.output_level(Slot::M0, Output::Uv), Some(0.0));
    s.assert_healthy();
    s.finish();

    // C1: red LED on with FP1 enabled (set-point 0 < signal: red), no errors.
    let s = sim(PhysicsParams::default(), 0.4, 15);
    s.start(
        &["cycle", "c1"],
        &[("cycle.fp1_enabled", Value::Bool(true)), ("cycle.fp1_led", Value::String("LEDB".into()))],
    );
    s.run_for(45.0);
    s.assert_healthy();
    let red = s.f("c1.red");
    assert!(red == 0.0 || red == 1.0, "red {red}");
    s.finish();
}

/// With several FP channels the cycle measures them all before it writes
/// the results: no "writes take effect only when the handler returns"
/// warning on every cycle (seen on the device, 2026-12-10), and every
/// enabled channel gets its values.
#[test]
fn cycle_with_three_fp_channels_records_them_without_warnings() {
    let s = sim(PhysicsParams::default(), 0.4, 15);
    s.start(
        &["cycle"],
        &[
            ("cycle.mode", Value::String("off".into())),
            ("cycle.fp1_enabled", Value::Bool(true)),
            ("cycle.fp2_enabled", Value::Bool(true)),
            ("cycle.fp3_enabled", Value::Bool(true)),
        ],
    );
    s.run_for(130.0); // two cycles
    s.assert_healthy();
    assert!(s.f("cycle.cycles") >= 2.0);
    let warns: Vec<_> = s
        .rec
        .events(chibio_api::data::events::SCRIPT_LOG)
        .into_iter()
        .filter(|(_, d)| d["level"] == "warn")
        .collect();
    assert!(warns.is_empty(), "warnings: {warns:?}");
    for k in 1..=3 {
        assert!(s.f(&format!("cycle.fp{k}_base")) > 0.0, "fp{k}_base not measured");
    }
    // The cycle's record carries the FP values of that cycle (they were
    // missing: `add_fp_fields` changed a copy of the row).
    let rows: Vec<_> = s
        .rec
        .samples()
        .into_iter()
        .filter(|(src, v)| src == "cycle" && v.contains_key("cycle.od"))
        .collect();
    let last = &rows.last().expect("a cycle record").1;
    for k in 1..=3 {
        for f in ["base", "emit1", "emit2"] {
            let name = format!("cycle.fp{k}_{f}");
            assert_eq!(last.get(&name), Some(&Value::Float(s.f(&name))), "{name} in {last:?}");
        }
    }
    s.finish();
}

/// A regulated reactor whose IR thermometer fails (no answer, then garbage):
/// the thermostat keeps heating with a decaying duty instead of switching
/// off, never runs away, and resumes normal control when the sensor is back.
#[test]
fn thermostat_flies_blind_while_the_ir_thermometer_fails() {
    use chibio_api::backend::TempSensor;
    use chibio_sim::{FailKind, SensorFault};
    let s = sim(PhysicsParams::default(), 0.05, 13);
    // pump1 doses (rate 0.02, as `cycle` would set it), so the MPC term is
    // positive; blind runs must not use it.
    s.start(
        &["thermostat"],
        &[("thermostat.target", Value::Float(34.0)), ("hw.pump1.rate", Value::Float(0.02))],
    );
    s.run_for(3.0 * 3600.0); // settle at the set-point
    let steady = s.f("hw.heater.duty");
    assert!(steady > 0.0, "no steady heating ({steady})");

    let integral = || s.host.script_state("thermostat").unwrap()["integral"].as_f64().unwrap();
    let faults = || s.host.script_state("thermostat").unwrap()["faults"].as_f64().unwrap();

    // No answer: every blind run's duty is the decaying integral alone (no
    // MPC, although MPC alone would be ~0.38 here), 0 within 50 runs, and it
    // stays 0; no failure.
    s.sim.set_sensor_fault(Slot::M0, TempSensor::Ir, Some(SensorFault::Fail(FailKind::Bus)));
    let mut i_prev = integral();
    let mut runs_seen = 0.0;
    for _ in 0..(60 * 60) {
        s.run_for(1.0);
        let n = faults();
        if n == runs_seen {
            continue;
        }
        runs_seen = n;
        let (d, i) = (s.f("hw.heater.duty"), integral());
        assert!(
            (d - (i_prev - 0.02).max(0.0)).abs() < 1e-9 && (d - i).abs() < 1e-9,
            "run {n}: duty {d}, integral {i_prev} -> {i} (steady duty {steady})"
        );
        assert_eq!(s.f("hw.heater.duty"), d);
        i_prev = i;
        if n >= 51.0 {
            break;
        }
    }
    assert!(runs_seen >= 51.0, "only {runs_seen} blind runs");
    assert_eq!(s.f("hw.heater.duty"), 0.0, "duty not 0 after 51 blind runs");
    s.run_for(600.0);
    assert_eq!(s.f("hw.heater.duty"), 0.0, "heater came back on while still blind");
    // One warning at the first blind run, at most one when the duty reached 0,
    // none per run.
    let logs = format!("{:?}", s.rec.events("script_log"));
    assert_eq!(logs.matches("flying blind").count(), 1, "{logs}");
    assert!(logs.matches("has decayed to 0").count() <= 1, "{logs}");
    assert!(s.sim.snapshot(Slot::M0).unwrap().temp_c < 36.0);

    // Sensor back for a while, then garbage above 100 deg C: the HAL's glitch
    // filter flags it, handled like a missing reading.
    s.sim.set_sensor_fault(Slot::M0, TempSensor::Ir, None);
    s.run_for(600.0);
    assert_eq!(faults(), 0.0);
    assert!(s.f("hw.heater.duty") > 0.0, "heater stayed off after the readings returned");
    s.sim.set_sensor_fault(Slot::M0, TempSensor::Ir, Some(SensorFault::Fixed(120.0)));
    s.run_for(120.0);
    assert!(faults() >= 3.0);
    assert!(s.f("hw.heater.duty") <= 0.1, "garbage raised the duty: {}", s.f("hw.heater.duty"));
    assert!(s.sim.snapshot(Slot::M0).unwrap().temp_c < 36.0);

    // Sensor back: normal control resumes and holds the set-point again.
    s.sim.set_sensor_fault(Slot::M0, TempSensor::Ir, None);
    s.run_for(2.0 * 3600.0);
    assert_eq!(faults(), 0.0);
    let t = s.sim.snapshot(Slot::M0).unwrap().temp_c;
    assert!((t - 34.0).abs() < 1.0, "not back at the set-point: {t}");
    s.assert_healthy();
    s.finish();
}

/// `pulse` / `pump_run` (docs/controlscripts.md, "Timed actions") on the simulated HAL: HAL-timed,
/// a `done` event when they end, a warning if one ended early, and errors.
#[test]
fn timed_actions_report_their_end() {
    let s = sim(PhysicsParams::default(), 0.3, 21);
    let src = r#"
        own(["led_d", "uv", "pump3"]);
        export("log", #{ default: "" });
        on(after(1.0), "handle_tick");   // after the adapters took the lease
        on(event("t.lit"), "handle_lit");
        on(event("t.dosed"), "handle_dosed");
        on(event("t.bad"), "handle_bad");
        fn handle_tick(info) {
            pulse("led_d", 0.2, 3.0, #{ done: "lit", args: ["D"] });
            pump_run("pump3", 2.0, #{ dir: -1, done: "dosed" });
            pulse("uv", 0.5, 5000.0, #{ done: "bad" });   // > max_pulse (3600 s): the HAL rejects it
        }
        fn handle_lit(info, data) { t.log += data + "lit@" + info.time.round() + ";"; }
        fn handle_dosed(info) { t.log += "dosed;"; }
        fn handle_bad(info)   { t.log += "bad;"; }
    "#;
    s.host.load(&[("t".to_string(), src.to_string())]).unwrap();
    s.host.start(StartOptions::default()).unwrap();
    super::activate_all(&s.host);
    s.run_for(2.0);
    let lvl = s.sim.output_level(Slot::M0, Output::Led(Led::D)).unwrap();
    assert!((lvl - 0.2).abs() < 1e-3, "{lvl}");
    assert_eq!(s.sim.pump_drive(Slot::M0, PumpId::P3), Some(PumpDrive::Reverse));
    assert_eq!(s.store.get("t.log").unwrap(), Value::String("bad;".into()));
    assert!(s.host.status()[0].last_error.is_none(), "a rejected action is not a failed run");
    s.run_for(4.0);
    assert_eq!(s.sim.output_level(Slot::M0, Output::Led(Led::D)), Some(0.0));
    let log = s.store.get("t.log").unwrap().to_string();
    assert!(log.contains("Dlit@4") && log.contains("dosed;"), "{log}");
    assert_eq!(s.sim.pump_drive(Slot::M0, PumpId::P3), Some(PumpDrive::Off));
    // hw.led_d.level stayed 0 throughout: the pulse is the HAL's.
    assert_eq!(s.f("hw.led_d.level"), 0.0);
    s.finish();
}

#[test]
fn timed_action_arguments_are_checked() {
    let h = super::harness();
    for (body, err) in [
        (r#"pulse("led_e", 0.2, 3.0);"#, "not owned by this script"),
        (r#"pulse("stir", 0.2, 3.0);"#, "not a timed resource"),
        (r#"pulse("led_d", 0.0, 3.0);"#, "level must be in (0, 1]"),
        (r#"pulse("led_d", 0.2, 0.0);"#, "seconds must be"),
        (r#"hw.led_d.level = 0.1; pulse("led_d", 0.2, 3.0);"#, "hw.led_d.level must be 0"),
        (r#"pump_run("pump1", 2.0, #{ dir: 2 });"#, "dir must be 1 or -1"),
        (r#"pump_run("pump1", 2.0, #{ speed: 1 });"#, "unknown option"),
    ] {
        let h2 = super::harness();
        let src = format!(
            r#"own(["led_d", "pump1"]); on(every(100.0), "handle_tick"); fn handle_tick(info) {{ {body} }}"#
        );
        h2.run(&[("x", &src)]);
        h2.adv(1.0);
        let e = h2.errors("x");
        assert!(e.first().is_some_and(|m| m.contains(err)), "{body}: {e:?}");
    }
    drop(h);
}

/// A timed action that ends early (the HAL reports `fault`) is a warning in
/// the script's log; its `done` event still comes.
#[test]
fn a_timed_action_ending_early_warns() {
    use crate::adapters::testutil::Call;
    use chibio_api::hal::{ActionCompletion, CompletionReason, TimedAction};
    let h = super::harness();
    h.run(&[(
        "t",
        r#"
        own(["led_d"]);
        export("n", #{ default: 0 });
        on(after(1.0), "handle_tick");
        on(event("t.lit"), "handle_lit");
        fn handle_tick(info) { pulse("led_d", 0.2, 10.0, #{ done: "lit" }); }
        fn handle_lit(info)  { t.n += 1; }
    "#,
    )]);
    h.adapters.step(); // takes the lease for t's resources
    h.adv(1.0);
    let tag = h
        .reactor
        .calls()
        .into_iter()
        .find_map(|c| match c {
            Call::Pulse { tag, .. } => tag,
            _ => None,
        })
        .unwrap_or_else(|| panic!("no tagged pulse: {:?} {:?}", h.reactor.calls(), h.errors("t")));
    h.reactor.push_completion(ActionCompletion {
        seq: 0,
        tag,
        action: TimedAction::Pulse { output: Output::Led(Led::D), level: 0.2 },
        requested: Duration::from_secs(10),
        ran: Duration::from_secs(2),
        age: Duration::ZERO,
        reason: CompletionReason::Fault,
    });
    // The completion thread polls the mock in real time.
    let t0 = std::time::Instant::now();
    while h.store.get("t.n").unwrap() != Value::Int(1) {
        assert!(t0.elapsed() < Duration::from_secs(5), "no done event");
        std::thread::sleep(Duration::from_millis(20));
        h.settle();
    }
    let logs = format!("{:?}", h.rec.events("script_log"));
    assert!(logs.contains("led_d ended early (fault) after 2.0 s of 10.0 s"), "{logs}");
}

/// A pump-out longer than the period (chemostat_p1 = 1: pump2 runs 63 s)
/// delays the next cycle until it has ended and the culture was stirred for
/// min_mix_s: no measurement and no stirring while pump2 runs.
#[test]
fn a_cycle_waits_for_the_previous_pump_out() {
    let s = sim(PhysicsParams::default(), 0.3, 23);
    s.start(
        &["cycle"],
        &[
            ("cycle.mode", Value::String("chemostat".into())),
            ("cycle.chemostat_p1", Value::Float(1.0)),
        ],
    );
    let (mut pumping, mut overlap_laser, mut overlap_stir) = (0usize, 0usize, 0usize);
    for _ in 0..(8 * 60 * 10) {
        s.run_for(0.1);
        if s.sim.pump_drive(Slot::M0, PumpId::P2) == Some(PumpDrive::Forward) {
            pumping += 1;
            if s.sim.output_level(Slot::M0, Output::Laser650).unwrap_or(0.0) > 0.0 {
                overlap_laser += 1;
            }
            if s.sim.output_level(Slot::M0, Output::Stir).unwrap_or(0.0) > 0.0 {
                overlap_stir += 1;
            }
        }
    }
    assert!(pumping > 3 * 630, "pump2 ran {} s", pumping as f64 / 10.0);
    assert_eq!(overlap_laser, 0, "measured while pumping out");
    assert_eq!(overlap_stir, 0, "stirred while pumping out");
    let logs = format!("{:?}", s.rec.events("script_log"));
    assert!(logs.contains("delayed: the previous cycle has not ended"), "{logs}");
    // Cycle 1 flushes (16 s); from cycle 2 on a cycle takes ≈ 5 + measure +
    // 63.5 + 20 s of mixing ≈ 95 s, rounded up to the 5 s tick: ≈ 6 in 8 min.
    let n = s.f("cycle.cycles");
    assert!((5.0..=6.0).contains(&n), "cycles {n}");
    s.assert_healthy();
    s.finish();
}

/// Review A2: an outage that begins just before a cycle start (here the tick
/// due at 60 s) must not start the cycle twice. The first tick after the
/// resume ran with `info.scheduled` = its old due time, so the cycle's expected
/// end was already in the past and the next tick started it again.
#[test]
fn a_pause_just_before_a_cycle_start_starts_the_cycle_once() {
    let s = sim(PhysicsParams::default(), 0.3, 29);
    s.start(&["cycle"], &[]);
    s.run_for(57.0);
    s.assert_healthy();
    assert_eq!(s.f("cycle.cycles"), 1.0, "cycle 1 should have been measured by 57 s");
    s.host.pause();
    s.run_for(120.0);
    s.host.resume();
    // The resumed tick (t = 177 s) starts cycle 2; the double start came 5 s
    // later. 40 s later cycle 2 is complete and cycle 3 (due 237 s) not started.
    s.run_for(40.0);
    s.assert_healthy();
    assert_eq!(s.f("cycle.cycles"), 2.0);
    let rows = s.rec.samples().iter().filter(|(src, _)| src == "cycle").count();
    assert_eq!(rows, 2, "one measurement row per cycle: the cycle after the outage must start exactly once");
    s.finish();
}

// ---------------------------------------------------------------------------
// OD calibration (docs/controlscripts.md, "od_calibration") and `thermostat.thermalized`
// ---------------------------------------------------------------------------

use crate::adapters::measure::od_from_raw;

const CAL: (f64, f64) = (0.226, 1.833); // legacy a, b

#[test]
fn od_formulas_round_trip_and_match_the_oracle() {
    let (a, b) = CAL;
    let mut cal = Pure::new("od_calibration");
    let mut cyc = Pure::new("cycle");
    for raw in [1500.0, 12000.0, 20000.0, 30000.0, 64000.0] {
        for zero in [20000.0, 65000.0, 90000.0] {
            let i = json!({"raw": raw, "zero": zero, "a": a, "b": b});
            let want = od_from_raw(raw, zero, a, b);
            assert!(close(cal.call("od_from_raw", &i).as_f64().unwrap(), want), "{i}");
            assert!(close(cyc.call("od_from_raw", &i).as_f64().unwrap(), want), "{i}");
        }
    }
    // raw ~ 0 and a zero of 0 give 0, not an error.
    assert_eq!(cyc.call("od_from_raw", &json!({"raw": 0.0, "zero": 6e4, "a": a, "b": b})), json!(0.0));
    assert_eq!(cyc.call("od_from_raw", &json!({"raw": 5e3, "zero": 0.0, "a": a, "b": b})), json!(0.0));
    // The inverse: the zero for which a raw reading reads as the true OD.
    for (a, b) in [(a, b), (0.5, 1.0), (1e-3, 2.0)] {
        for true_od in [0.0, 0.05, 0.5, 1.2, 3.0] {
            for raw in [3000.0, 20000.0] {
                let z = cal
                    .call("zero_from_raw", &json!({"raw": raw, "true_od": true_od, "a": a, "b": b}))
                    .as_f64()
                    .unwrap();
                let back = od_from_raw(raw, z, a, b);
                assert!((back - true_od).abs() < 1e-9, "a {a} b {b} od {true_od}: {back}");
            }
        }
    }
    // A blank (OD 0) needs no correction; a negative true OD counts as 0.
    let mut z0 = |od: f64| cal.call("zero_from_raw", &json!({"raw": 7000.0, "true_od": od, "a": a, "b": b}));
    assert!(close(z0(0.0).as_f64().unwrap(), 7000.0));
    assert!(close(z0(-1.0).as_f64().unwrap(), 7000.0));
    // Linear curve (a = 0); no curve at all (a = b = 0): no solution.
    let lin = cal.call("zero_from_raw", &json!({"raw": 1000.0, "true_od": 1.0, "a": 0.0, "b": 2.0}));
    assert!(close(lin.as_f64().unwrap(), 1000.0 * 10f64.powf(0.5)));
    assert_eq!(
        cal.call("zero_from_raw", &json!({"raw": 1000.0, "true_od": 1.0, "a": 0.0, "b": 0.0})),
        J::Null
    );
}

#[test]
fn od_settling_test() {
    let mut cal = Pure::new("od_calibration");
    let st = cal.call("window_stats", &json!({"xs": [10.0, 12.0, 14.0], "ts": [0.0, 10.0, 20.0]}));
    assert_eq!(st["n"], 3);
    assert!(close(st["mean"].as_f64().unwrap(), 12.0));
    assert!(close(st["sd"].as_f64().unwrap(), 2.0));
    assert!(close(st["se"].as_f64().unwrap(), 2.0 / 3f64.sqrt()));
    assert!(close(st["slope"].as_f64().unwrap(), 0.2));
    assert!(close(st["span"].as_f64().unwrap(), 20.0));
    // Degenerate windows.
    let st0 = cal.call("window_stats", &json!({"xs": [], "ts": []}));
    assert_eq!((st0["n"].as_i64(), st0["mean"].as_f64()), (Some(0), Some(0.0)));
    let st1 = cal.call("window_stats", &json!({"xs": [5.0], "ts": [3.0]}));
    assert_eq!((st1["se"].as_f64(), st1["slope"].as_f64()), (Some(0.0), Some(0.0)));

    let verdict = |cal: &mut Pure, xs: Vec<f64>, n_min: i64, tol: f64| {
        let ts: Vec<f64> = (0..xs.len()).map(|k| k as f64 * 30.0).collect();
        let st = cal.call("window_stats", &json!({"xs": xs, "ts": ts}));
        cal.call("settle_test", &json!({"st": st, "n_min": n_min, "rel_tol": tol}))
    };
    // Not enough readings yet.
    let v = verdict(&mut cal, vec![20000.0; 4], 10, 0.003);
    assert_eq!(v["settled"], false);
    assert!(v["why"].as_str().unwrap().contains("4 of 10"), "{v}");
    // Constant readings settle.
    assert_eq!(verdict(&mut cal, vec![20000.0; 10], 10, 0.003)["settled"], true);
    // Noise: se = sd / sqrt(n) over the tolerance (sd ~ 1 % of the mean, n = 4).
    let noisy = vec![19800.0, 20200.0, 19800.0, 20200.0];
    let v = verdict(&mut cal, noisy.clone(), 4, 0.003);
    assert_eq!(v["settled"], false);
    assert!(v["why"].as_str().unwrap().contains("too noisy"), "{v}");
    // … which a larger tolerance accepts.
    assert_eq!(verdict(&mut cal, noisy, 4, 0.02)["settled"], true);
    // A drift: 0.2 % per reading over 10 readings, no noise around the line.
    let drift: Vec<f64> = (0..10).map(|k| 20000.0 + 40.0 * k as f64).collect();
    let v = verdict(&mut cal, drift, 10, 0.003);
    assert_eq!(v["settled"], false);
    assert!(v["why"].as_str().unwrap().contains("drifting"), "{v}");
    // No light.
    let v = verdict(&mut cal, vec![0.0; 10], 10, 0.003);
    assert_eq!(v["settled"], false);
    assert!(v["why"].as_str().unwrap().contains("no light"), "{v}");
}

#[test]
fn thermalized_in_the_simulation() {
    let s = sim(PhysicsParams::default(), 0.0, 5);
    s.sim.set_temp(Slot::M0, 30.0);
    s.start_with(
        &["thermostat"],
        &[
            ("thermostat.target", Value::Float(30.0)),
        ],
        false,
    );
    let th = |s: &Sim| s.store.get("thermostat.thermalized").unwrap() == Value::Bool(true);
    // The hold is 300 s: runs at 0 (starts false) ... 300.
    s.run_for(250.0);
    assert!(!th(&s));
    s.run_for(100.0);
    assert!(th(&s), "held for 300 s");
    // Deactivation: false at once (not persisted) and the first run after the
    // next activation starts from false although the temperature is fine.
    s.host.deactivate("thermostat", "user").unwrap();
    assert!(!th(&s));
    assert!(!s.host.snapshot().values.contains_key(&"thermostat.thermalized".parse().unwrap()));
    s.host.activate("thermostat").unwrap();
    s.run_for(1.0);
    assert!(!th(&s));
    s.assert_healthy();
    s.finish();
}

/// A fresh simulated reactor (25 C ambient, default physics) reaches
/// `thermostat.thermalized` at a target of 35 without any other option
/// changes. The approach is not a plateau
/// but slow: the legacy PI constants (integral 0.0005/s, P 0.25) against a
/// plant with a 300 s time constant need about 20 min to bring the IR within
/// 0.5 C (it passes 34.4 C at about 10 min), plus the 300 s hold.
#[test]
fn a_fresh_simulation_thermalizes() {
    for seed in [1, 5, 9] {
        let s = sim(PhysicsParams::default(), 0.0, seed);
        s.start_with(&["thermostat"], &[("thermostat.target", Value::Float(35.0))], false);
        let th = |s: &Sim| s.store.get("thermostat.thermalized").unwrap() == Value::Bool(true);
        s.run_for(600.0);
        assert!(!th(&s), "seed {seed}: thermalized after 10 min");
        let ir = s.sim.snapshot(Slot::M0).unwrap().temp_c;
        assert!((34.0..35.0).contains(&ir), "seed {seed}: IR {ir} after 10 min");
        s.run_for(1200.0); // 30 min in all
        assert!(th(&s), "seed {seed}: not thermalized after 30 min, IR {}", s.sim.snapshot(Slot::M0).unwrap().temp_c);
        let ir = s.sim.snapshot(Slot::M0).unwrap().temp_c;
        assert!((ir - 35.0).abs() < 0.5, "seed {seed}: IR {ir}");
        s.assert_healthy();
        s.finish();
    }
}

const THERMOSTAT_STUB: &str =r#"export("thermalized", #{ default: true, persist: false });"#;

#[test]
fn cycle_needs_the_calibration() {
    let h = harness();
    h.load(&[("od_calibration", ODCAL), ("cycle", CYCLE)]).unwrap();
    h.host.start(StartOptions::default()).unwrap();
    match h.host.activate("cycle") {
        Err(chibio_api::control::ControlError::Script { script, message }) => {
            assert_eq!(script, "cycle");
            assert!(
                message.contains("OD not calibrated in this experiment: run the calibration first"),
                "{message}"
            );
        }
        e => panic!("{e:?}"),
    }
    assert_eq!(h.store.owner_of("stir"), Some(Owner::None));
    h.store.write("od_calibration.calibrated", Value::Bool(true), Writer::Runtime).unwrap();
    h.store.write("od_calibration.zero", Value::Float(30000.0), Writer::Runtime).unwrap();
    h.reactor.set_spectrum_fn(|r| vec![30000; r.bands.len()]);
    h.activate("cycle");
    assert_eq!(h.status("cycle").state, ScriptState::Idle);
    // The cycle's OD comes from its raw reading through the experiment's zero: a blank reads 0.
    h.adv(70.0);
    assert!(h.errors("cycle").is_empty(), "{:?}", h.errors("cycle"));
    assert_eq!(h.f("cycle.od"), 0.0);
    assert_eq!(h.f("hw.od.raw"), 30000.0);
}

#[test]
fn od_calibration_rejects_an_implausible_zero_and_can_be_cancelled() {
    let h = harness();
    h.reactor.set_spectrum_fn(|r| vec![30000; r.bands.len()]);
    h.load(&[("thermostat", THERMOSTAT_STUB), ("od_calibration", ODCAL)]).unwrap();
    h.host.start(StartOptions::default()).unwrap();
    h.set_api("od_calibration.n_min", 3);
    h.set_api("od_calibration.interval_s", 6.0);
    // The thermostat is not thermalized (here: the stub says so): the script waits.
    h.store.write("thermostat.thermalized", Value::Bool(false), Writer::Runtime).unwrap();
    assert_eq!(h.f("od_calibration.calibrated_at"), -1.0);
    h.activate("od_calibration");
    h.adv(60.0);
    assert_eq!(h.get("od_calibration.status"), Value::from("waiting_temperature"));
    assert_eq!(h.store.owner_of("stir"), Some(Owner::Script("od_calibration".into())));
    assert_eq!(h.f("hw.stir.level"), 0.5);
    assert_eq!(h.f("hw.od.raw"), 0.0, "no measurement while waiting");
    // A cancel leaves the previous zero and `calibrated` alone.
    h.host.deactivate("od_calibration", "user").unwrap();
    assert_eq!(h.get("od_calibration.calibrated"), Value::Bool(false));
    assert_eq!(h.get("od_calibration.status"), Value::from("idle"));
    assert_eq!(h.store.owner_of("stir"), Some(Owner::None));

    // Thermalized, but a true OD of 10 would need a zero of ~1.6e8: not accepted.
    h.store.write("thermostat.thermalized", Value::Bool(true), Writer::Runtime).unwrap();
    h.set_api("od_calibration.true_od", 10.0);
    h.activate("od_calibration");
    h.adv(120.0);
    assert_eq!(h.get("od_calibration.calibrated"), Value::Bool(false));
    assert_eq!(h.get("od_calibration.status"), Value::from("measuring"));
    assert!(h.get("od_calibration.message").to_string().contains("outside 0 .. 100000"));
    assert_eq!(h.f("od_calibration.mean"), 30000.0);
    let warns: Vec<_> = h
        .rec
        .events(chibio_api::data::events::SCRIPT_LOG)
        .into_iter()
        .filter(|(s, d)| s == "od_calibration" && d["level"] == "warn")
        .collect();
    assert_eq!(warns.len(), 1, "warned once: {warns:?}");
    // The user corrects the true OD: the script settles, keeps the zero, records it and ends itself.
    h.set_api("od_calibration.true_od", 0.5);
    h.adv(40.0);
    assert_eq!(h.get("od_calibration.calibrated"), Value::Bool(true));
    // `calibrated_at` is the experiment time of the acceptance; -1 before.
    let at = h.f("od_calibration.calibrated_at");
    assert!(at > 100.0 && at <= h.host.t_exp() + 1e-9, "calibrated_at {at}, t_exp {}", h.host.t_exp());
    let zero = h.f("od_calibration.zero");
    let (a, b) = CAL;
    assert!((od_from_raw(30000.0, zero, a, b) - 0.5).abs() < 1e-9, "{zero}");
    assert_eq!(h.state("od_calibration")["zero"], json!(zero));
    assert_eq!(h.status("od_calibration").state, ScriptState::Inactive);
    assert_eq!(h.store.owner_of("stir"), Some(Owner::None));
    let rows: Vec<_> = h.rec.samples().into_iter().filter(|(s, v)| s == "od_calibration" && v.get("od_calibration.zero").is_some()).collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].1["od_calibration.raw"], Value::Float(30000.0));
    assert_eq!(rows[0].1["od_calibration.true_od"], Value::Float(0.5));
    let off = h.rec.events(chibio_api::data::events::SCRIPT_DEACTIVATED);
    assert_eq!(off.last().unwrap().1["by"], "self");
    // `zero` and `calibrated` are checkpointed, the progress values are not.
    let snap = h.host.snapshot();
    assert!(snap.values.contains_key(&"od_calibration.zero".parse().unwrap()));
    assert!(snap.values.contains_key(&"od_calibration.calibrated".parse().unwrap()));
    assert!(snap.values.contains_key(&"od_calibration.calibrated_at".parse().unwrap()));
    assert!(!snap.values.contains_key(&"od_calibration.status".parse().unwrap()));
    assert!(h.errors("od_calibration").is_empty(), "{:?}", h.errors("od_calibration"));
}

#[test]
fn od_calibration_in_the_simulation() {
    let s = sim(PhysicsParams::default(), 0.0, 3);
    s.sim.set_temp(Slot::M0, 30.0);
    s.start_with(
        &["thermostat", "od_calibration"],
        &[
            ("thermostat.target", Value::Float(30.0)),
            ("od_calibration.n_min", Value::Int(3)),
            ("od_calibration.interval_s", Value::Float(6.0)),
            ("od_calibration.rel_tol", Value::Float(0.05)),
        ],
        false,
    );
    // Waits for the thermostat first (thermalized from t = 300).
    s.run_for(250.0);
    assert_eq!(s.store.get("od_calibration.status").unwrap(), Value::from("waiting_temperature"));
    s.run_for(200.0);
    s.assert_healthy();
    assert_eq!(s.store.get("od_calibration.calibrated").unwrap(), Value::Bool(true));
    // The blank of the simulated optics (`od0_counts` x laser 0.5 = 20000, noise).
    let zero = s.f("od_calibration.zero");
    assert!((zero - 20_000.0).abs() < 2_000.0, "{zero}");
    assert!(!s.host.active_scripts().contains(&"od_calibration".to_string()));
    assert!(s.host.active_scripts().contains(&"thermostat".to_string()));
    s.finish();
}

/// Legacy `runExperiment` converts each of the 4 readings to an OD and
/// averages the ODs; the OD of the mean reading is another number (the
/// formula is not linear).
#[test]
fn cycle_averages_the_ods_of_the_single_readings() {
    let h = harness();
    h.load(&[("od_calibration", ODCAL), ("cycle", CYCLE)]).unwrap();
    h.host.start(StartOptions::default()).unwrap();
    h.store.write("od_calibration.calibrated", Value::Bool(true), Writer::Runtime).unwrap();
    let zero = 30000.0;
    h.store.write("od_calibration.zero", Value::Float(zero), Writer::Runtime).unwrap();
    let readings = [12000u16, 40000, 18000, 36000];
    let n = std::sync::atomic::AtomicUsize::new(0);
    h.reactor.set_spectrum_fn(move |r| {
        let i = n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) % 4;
        vec![readings[i]; r.bands.len()]
    });
    h.activate("cycle");
    h.adv(70.0);
    assert!(h.errors("cycle").is_empty(), "{:?}", h.errors("cycle"));
    let (a, b) = (h.f("hw.od.cal_a"), h.f("hw.od.cal_b"));
    let ods: Vec<f64> = readings.iter().map(|r| od_from_raw(f64::from(*r), zero, a, b)).collect();
    let mean_of_ods = ods.iter().sum::<f64>() / 4.0;
    let mean_raw = readings.iter().map(|r| f64::from(*r)).sum::<f64>() / 4.0;
    let od_of_mean = od_from_raw(mean_raw, zero, a, b);
    assert!((mean_of_ods - od_of_mean).abs() > 1e-3, "the test must tell the two apart");
    assert!((h.f("cycle.od") - mean_of_ods).abs() < 1e-9, "{} vs {mean_of_ods}", h.f("cycle.od"));
    assert_eq!(h.f("hw.od.raw"), mean_raw, "hw.od.raw stays the mean raw reading");
}

// ---------------------------------------------------------------------------
// legacy_control
// ---------------------------------------------------------------------------

/// Replays a `regulate_od*.json` file through `legacy_control`'s handlers: each step is a
/// fresh activation with the legacy state as the script's `persist` defaults and the OD
/// in place of the measured one; compared 5 s later (settled, measured, regulated).
/// Unlike `cycle`, pump 2 is not clamped. Returns (compared, skipped) steps.
fn replay_legacy_control(file: &str) -> (usize, usize) {
    let v = vectors(file);
    let (mut errs, mut steps, mut skipped) = (Vec::new(), 0, 0);
    for case in v["cases"].as_array().unwrap() {
        let cname = case["name"].as_str().unwrap();
        for (k, st) in case["steps"].as_array().unwrap().iter().enumerate() {
            let ctx = format!("{file}/{cname}[{k}]");
            let (inp, want) = (&st["input"], &st["output"]);
            let f = |k: &str| inp[k].as_f64().unwrap();
            // Legacy crashes, and what the options or the script cannot be given.
            if !want["exception"].is_null() || f("OD.target") < 0.0 || f("Experiment.cycles") < 1.0 {
                skipped += 1;
                continue;
            }
            let on = |k: &str| inp[k] == json!(1);
            let mut code = LEGACY_CONTROL.to_string();
            let mut put = |from: &str, to: String| {
                assert!(code.contains(from), "{from}");
                code = code.replacen(from, &to, 1); // (the declaration comes first)
            };
            let array = |k: &str, n: usize| {
                let a = inp[k].as_array().unwrap();
                let a: Vec<f64> = a[a.len().saturating_sub(n)..].iter().map(|x| x.as_f64().unwrap()).collect();
                format!("{a:?}")
            };
            put("persist.cycles = 0;", format!("persist.cycles = {};", f("Experiment.cycles") as i64 - 1));
            put("persist.od_record = [];", format!("persist.od_record = {};", array("OD.record", 1)));
            put("persist.time_record = [];", format!("persist.time_record = {};", array("time.record", 2)));
            put("persist.pump1_record = [];", format!("persist.pump1_record = {};", array("Pump1.record", 10)));
            put("persist.od_integral = 0.0;", format!("persist.od_integral = {:?};", f("OD.Integral")));
            put("persist.od_integral2 = 0.0;", format!("persist.od_integral2 = {:?};", f("OD.Integral2")));
            put("persist.zigzag_target = 0.0;", format!("persist.zigzag_target = {:?};", f("Zigzag.target")));
            put("persist.zigzag_switch = 0;", format!("persist.zigzag_switch = {};", f("Zigzag.SwitchPoint") as i64));
            put("persist.zigzag_was_on = false;", format!("persist.zigzag_was_on = {};", on("Zigzag.ON")));
            put("growth_rate\", #{ default: 2.0,", format!("growth_rate\", #{{ default: {:?},", f("GrowthRate.current")));
            put("let od_now = mean_od(readings);", format!("let od_now = {:?};", f("OD.current")));

            let h = harness();
            h.load(&[("legacy_control", &code)]).unwrap();
            h.host.start(StartOptions::default()).unwrap();
            let set = |k: &str, v: Value| h.set_api(&format!("legacy_control.{k}"), v);
            set("od_on", Value::Bool(true));
            set("od_target", Value::Float(f("OD.target")));
            set("volume", Value::Float(f("Volume.target")));
            set("chemostat_on", Value::Bool(on("Chemostat.ON")));
            set("chemostat_p1", Value::Float(f("Chemostat.p1")));
            set("zigzag_on", Value::Bool(on("Zigzag.ON")));
            set("zigzag_width", Value::Float(f("Zigzag.Zig")));
            set("pump1_direction", Value::Int(f("Pump1.direction") as i64));
            set("pump2_direction", Value::Int(f("Pump2.direction") as i64));
            h.activate("legacy_control");
            h.adv(7.0); // settle 5 s + the pauses between the 4 readings
            assert!(h.errors("legacy_control").is_empty(), "{ctx}: {:?}", h.errors("legacy_control"));
            let m = h.state("legacy_control");
            assert_eq!(m["cycles"], inp["Experiment.cycles"], "{ctx}");
            steps += 1;
            cmp(&mut errs, &ctx, "Pump1.target", &json!(h.f("hw.pump1.rate")), &want["Pump1.target"]);
            // (The pump's duty is limited to 1; the target itself is not.)
            let p2 = want["Pump2.target"].as_f64().unwrap().clamp(-1.0, 1.0);
            cmp(&mut errs, &ctx, "Pump2.target", &json!(h.f("hw.pump2.rate")), &json!(p2));
            cmp(&mut errs, &ctx, "OD.Integral", &m["od_integral"], &want["OD.Integral"]);
            cmp(&mut errs, &ctx, "OD.Integral2", &m["od_integral2"], &want["OD.Integral2"]);
            cmp(&mut errs, &ctx, "Zigzag.target", &m["zigzag_target"], &want["Zigzag.target"]);
            cmp(&mut errs, &ctx, "Zigzag.SwitchPoint", &m["zigzag_switch"], &want["Zigzag.SwitchPoint"]);
            cmp(&mut errs, &ctx, "GrowthRate.current", &json!(h.f("legacy_control.growth_rate")), &want["GrowthRate.current"]);
        }
    }
    assert!(errs.is_empty(), "{} mismatches:\n{}", errs.len(), errs.join("\n"));
    (steps, skipped)
}

#[test]
fn legacy_control_regulation_matches_legacy_vectors() {
    let (steps, skipped) = replay_legacy_control("regulate_od");
    assert_eq!(steps + skipped, 94);
    assert!(skipped <= 4, "{skipped}"); // cycle 0, target < 0, two legacy crashes
    assert_eq!(replay_legacy_control("regulate_od_random"), (300, 0));
}

/// The chain of a cycle: what happens when, in two consecutive cycles, and that pump 1 is
/// restarted by every regulation step although its rate does not change (legacy).
#[test]
fn legacy_control_cycle_chain() {
    let s = sim(PhysicsParams::default(), 0.3, 5);
    s.start(
        &["legacy_control"],
        &[
            ("legacy_control.thermostat_target", Value::Float(33.0)),
            ("legacy_control.od_zero", Value::Float(20_000.0)),
            ("legacy_control.od_on", Value::Bool(true)),
            ("legacy_control.chemostat_on", Value::Bool(true)),
            ("legacy_control.chemostat_p1", Value::Float(0.05)),
            ("legacy_control.light_on", Value::Bool(true)),
        ],
    );
    // Switching times of pump 1, pump 2, the stirrer and the light.
    let mut log: Vec<(f64, usize, bool)> = Vec::new();
    let mut was = [false; 4];
    for i in 1..=(20 * 60 * 10) {
        s.run_for(0.1);
        let lv = |o| s.sim.output_level(Slot::M0, o).unwrap_or(0.0) > 0.0;
        let pump = |p| s.sim.pump_drive(Slot::M0, p) == Some(PumpDrive::Forward);
        let is = [pump(PumpId::P1), pump(PumpId::P2), lv(Output::Stir), lv(Output::Led(Led::D))];
        for k in 0..4 {
            if is[k] != was[k] {
                log.push((i as f64 / 10.0, k, is[k]));
            }
        }
        was = is;
    }
    s.assert_healthy();
    let times = |k: usize, on: bool| -> Vec<f64> {
        log.iter().filter(|e| e.1 == k && e.2 == on).map(|e| e.0).collect()
    };
    let (p1, p2, stir, light) = (times(0, true), times(1, true), times(2, true), times(3, true));
    assert!(p1.len() == 20 && p2.len() == 20 && stir.len() == 20 && light.len() == 20, "{log:?}");
    for c in 0..20 {
        let reg = p1[c] - 60.0 * c as f64; // the regulation step, in its cycle
        assert!((5.0..12.0).contains(&reg), "cycle {}: pump 1 on at {reg}", c + 1);
        assert!((p2[c] - p1[c]).abs() < 0.3 && (light[c] - p1[c]).abs() < 0.3, "cycle {}", c + 1);
        // Pump 2's on-time: 63 s x 0.25 in the flush cycles, else 63 s x (4 x 0.05 + 0.07).
        let on = 63.0 * if (c + 1) % 5 == 1 { 0.25 } else { 0.27 };
        assert!((times(0, false)[c] - p1[c] - 3.15).abs() < 0.3, "cycle {}: pump 1's on-time", c + 1);
        assert!((times(1, false)[c] - p2[c] - on).abs() < 0.3, "cycle {}: pump 2's on-time", c + 1);
        assert!((stir[c] - p1[c] - on - 0.5).abs() < 0.4, "cycle {}: the stirrer waits for pump 2", c + 1);
    }
    for (k, t) in times(2, false).iter().enumerate() {
        assert!((t - 60.0 * (k + 1) as f64).abs() < 0.5, "stirrer off at {t}");
        assert!((times(3, false)[k] - t).abs() < 0.3, "light off with the stirrer");
    }
    s.finish();
}

/// The controls of the legacy UI act at once, not at the next tick or cycle.
#[test]
fn legacy_control_switches_act_at_once() {
    let s = sim(PhysicsParams::default(), 0.3, 5);
    s.start(
        &["legacy_control"],
        &[
            ("legacy_control.thermostat_target", Value::Float(33.0)),
            ("legacy_control.od_zero", Value::Float(20_000.0)),
            ("legacy_control.od_on", Value::Bool(true)),
            ("legacy_control.light_on", Value::Bool(true)),
        ],
    );
    let start = s.clock.now();
    let until = |t: f64| s.run_for(t - (s.clock.now() - start).as_secs_f64());
    let set = |k: &str, v: Value| {
        crate::adapters::testutil::api_write(&s.store, &format!("legacy_control.{k}"), v).unwrap();
        s.run_for(0.05);
    };
    let level = |o| s.sim.output_level(Slot::M0, o).unwrap_or(0.0);
    let pump2 = || s.sim.pump_drive(Slot::M0, PumpId::P2) == Some(PumpDrive::Forward);

    // OD regulation off during the pump-out (a flush, 15.75 s): the pumps stop. On again:
    // they stay off until the next regulation step.
    until(15.0);
    assert!(pump2());
    set("od_on", Value::Bool(false));
    assert!(!pump2());
    set("od_on", Value::Bool(true));
    until(50.0);
    assert!(!pump2());
    // The records of the cycle are made after the pump-out: no pumping.
    assert_eq!(s.host.script_state("legacy_control").unwrap()["pump1_record"], json!([0.0]));

    // The stirring level, while stirring: at once, without a spin-up.
    assert!((level(Output::Stir) - 0.5).abs() < 0.01);
    set("stir_level", Value::Float(0.6));
    assert!((level(Output::Stir) - 0.6).abs() < 0.01);

    // Thermostat off: the heater is off at once. On: a step at once. The old chain's last
    // step (due about 90 s) switches the heater off, until the new chain's step at 103 s.
    until(70.0);
    assert!(level(Output::Heat) > 0.0);
    set("thermostat_on", Value::Bool(false));
    assert_eq!(level(Output::Heat), 0.0);
    until(73.0);
    set("thermostat_on", Value::Bool(true));
    until(75.0);
    assert!(level(Output::Heat) > 0.0);
    until(95.0);
    assert_eq!(level(Output::Heat), 0.0, "switched off by the superseded chain");
    until(105.0);
    assert!(level(Output::Heat) > 0.0);

    // The light's intensity, and the light off.
    assert!((level(Output::Led(Led::D)) - 0.1).abs() < 0.01);
    set("light_level", Value::Float(0.3));
    assert!((level(Output::Led(Led::D)) - 0.3).abs() < 0.01);
    set("light_on", Value::Bool(false));
    assert_eq!(level(Output::Led(Led::D)), 0.0);

    // The cycles are undisturbed.
    until(175.0);
    assert_eq!(s.store.get("legacy_control.cycles").unwrap(), Value::Int(3));
    s.assert_healthy();
    s.finish();
}
