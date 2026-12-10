//! FT-5a: corner-case scenarios for the `thermostat` (TH1-TH11) and
//! `od_calibration` (OC1-OC9) std scripts, rows of docs/FAULT-TEST-PLAN.md §2.
//! Everything runs in-process on virtual time (tier T1).
//!
//! Conventions: a scenario that needs the script's `persist` / `state`
//! (`script_state`) builds the rig first (`InProcRig::for_scenario`), taps the
//! coordinator through a weak reference ([`state_tap`]) and then runs the
//! scenario on that rig. Findings (bugs or deviations from legacy) are kept as
//! `#[ignore = "..."]` tests; run them with `-- --ignored`.

use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use chibio_api::backend::TempSensor;
use chibio_api::control::ReactorControl;
use chibio_api::data::RecordBody;
use chibio_api::vars::Value;
use chibio_control::coordinator::Coordinator;
use chibio_testkit::*;

type Map = serde_json::Map<String, serde_json::Value>;
type Tap<T> = Arc<Mutex<Vec<(f64, T)>>>;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// A condition that is always true and records `f(ctx)` with the (rig) time at
/// every observation of its window. Use it as `.at(Duration::ZERO, always(c))`.
fn tap<T: Send + 'static>(f: impl Fn(&CondCtx<'_>) -> T + Send + Sync + 'static) -> (Cond, Tap<T>) {
    let v: Tap<T> = Arc::default();
    let w = v.clone();
    (
        cond("tap", move |cx| {
            w.lock().unwrap().push((cx.obs.t, f(cx)));
            true
        }),
        v,
    )
}

/// Taps the script state (`persist` + `state`) of a script of reactor 0. The
/// sample also carries a few variables, as `v.<name>` (floats; bools as 0/1).
fn state_tap(rig: &InProcRig, script: &str) -> (Cond, Tap<Map>) {
    let w: Weak<Coordinator> = Arc::downgrade(rig.coordinator(0));
    let script = script.to_string();
    tap(move |cx| {
        let mut m = w.upgrade().and_then(|c| c.script_state(&script).ok()).unwrap_or_default();
        for name in [
            "heater.duty",
            "temp.ir",
            "temp.external",
            "pump1.rate",
            "thermostat.target",
            "thermostat.thermalized",
            "stir.level",
            "od_calibration.readings",
            "od_calibration.mean",
        ] {
            if let Some(v) = cx.var(0, name) {
                let x = match v {
                    Value::Bool(b) => Some(f64::from(u8::from(*b))),
                    v => v.as_f64(),
                };
                if let Some(x) = x {
                    m.insert(format!("v.{name}"), serde_json::json!(x));
                }
            }
        }
        m
    })
}

/// The duty the legacy PI + MPC formula gives for a sample of the state tap
/// (the integral already updated by the run; `v.temp.external` etc. of that
/// run) and an IR reading `ir`; `mpc` false: without the MPC term.
fn duty_for(m: &Map, ir: f64, mpc: bool) -> f64 {
    let (ext, rate, target) = (num(m, "v.temp.external"), num(m, "v.pump1.rate"), num(m, "v.thermostat.target"));
    let e = target - ir;
    let p = if e.abs() < 2.0 { 0.25 * e } else { 0.5 * e };
    let mpc = if mpc && ext > 0.0 { 2.5 * (ir - ext) * rate } else { 0.0 };
    (p + num(m, "integral") + mpc).clamp(0.0, 1.0)
}

/// The range of duties the formula gives for IR readings within +-0.6 C of
/// `v.temp.ir`: the variable is read after the run and can already have been
/// refreshed by one of the HAL interlock's reads (the sensor noise is a few
/// tenths of a degree).
fn duty_bounds(m: &Map, mpc: bool) -> (f64, f64) {
    let ir = num(m, "v.temp.ir");
    let v: Vec<f64> = (-12..=12).map(|k| duty_for(m, ir + 0.05 * f64::from(k), mpc)).collect();
    (v.iter().cloned().fold(f64::MAX, f64::min), v.iter().cloned().fold(f64::MIN, f64::max))
}

fn within_bounds(m: &Map, mpc: bool) -> bool {
    let (lo, hi) = duty_bounds(m, mpc);
    let d = num(m, "v.heater.duty");
    d >= lo - 0.02 && d <= hi + 0.02
}

fn num(m: &Map, k: &str) -> f64 {
    m.get(k).and_then(|v| v.as_f64()).unwrap_or(f64::NAN)
}

/// Samples as (seconds since the first sample, value).
fn rel<T: Clone>(t: &Tap<T>) -> Vec<(f64, T)> {
    let v = t.lock().unwrap();
    let t0 = v.first().map(|x| x.0).unwrap_or(0.0);
    v.iter().map(|(t, x)| (*t - t0, x.clone())).collect()
}

/// A thermostat scenario: the std scripts, the vial at `temp`, target `temp`.
fn thermo(name: &str, temp: f64) -> Scenario {
    Scenario::new(name).scripts(Scripts::Std).initial_temp(temp).set("thermostat.target", temp).active(&["thermostat"])
}

/// Runs the scenario on a rig built before (the rig is dropped afterwards).
fn go(sc: &Scenario, mut rig: InProcRig) -> ScenarioResult {
    let r = sc.run(&mut rig);
    drop(rig);
    r
}

fn warn_logs(cx: &CondCtx<'_>, script: &str) -> Vec<String> {
    cx.log
        .iter()
        .filter_map(|o| match &o.record.body {
            RecordBody::Event { event, data } if event == "script_log" && data["script"] == script && data["level"] == "warn" => {
                Some(data["message"].as_str().unwrap_or_default().to_string())
            }
            _ => None,
        })
        .collect()
}

fn events_named(cx: &CondCtx<'_>, name: &str) -> usize {
    cx.log.iter().filter(|o| matches!(&o.record.body, RecordBody::Event { event, .. } if event == name)).count()
}

fn ir_fault(f: SensorFault) -> Fault {
    Fault::Sensor { sensor: TempSensor::Ir, fault: f }
}

fn ext_fault(f: SensorFault) -> Fault {
    Fault::Sensor { sensor: TempSensor::External, fault: f }
}

fn duty_gt(x: f64) -> Cond {
    cond(&format!("heater.duty > {x}"), move |cx| cx.var_f64(0, "heater.duty").is_some_and(|d| d > x))
}

// ---------------------------------------------------------------------------
// TH1: target at the range edges
// ---------------------------------------------------------------------------

#[test]
fn th1_rejected_targets_leave_the_old_value() {
    let sc = thermo("th1-rejected-targets", 30.0).at(Duration::ZERO, always(var_eq("thermostat.target", 30.0))).run_for(mins(3.0));
    let mut rig = InProcRig::for_scenario(&sc);
    rig.apply(&set("thermostat.target", 30.0)).unwrap();
    // The cap of the (test) safety profile is 35; the store's own range is 0..50.
    for bad in [35.5, 36.0, 50.0, 1000.0, -0.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let e = rig.apply(&set("thermostat.target", bad));
        assert!(e.is_err(), "target {bad} must be rejected, got {e:?}");
    }
    assert!(rig.apply(&set("thermostat.target", "hot")).is_err(), "a string is not a temperature");
    assert!(rig.apply(&set("thermostat.target", true)).is_err(), "a bool is not a temperature");
    let o = rig.observe().unwrap();
    assert_eq!(o.reactors[0].vars.get("thermostat.target").and_then(|v| v.as_f64()), Some(30.0), "the old value is kept");
    go(&sc, rig).assert_ok();
}

#[test]
fn th1_target_edges_cap_zero_and_below_ambient() {
    // Target walks 30 -> 35 (the cap) -> 0 -> 20 (below the ambient 25) -> 35.
    let r = thermo("th1-target-edges", 30.0)
        .at(Duration::ZERO, never(truth_temp_between(36.0, 200.0)))
        .at(mins(1.0), set("thermostat.target", 35.0))
        .at(mins(1.0), expect_within(mins(2.0), duty_gt(0.2)))
        .at(mins(20.0), set("thermostat.target", 0.0))
        // Within a period the controller sees it: duty 0 for good, heater really off, no error.
        .during(mins(21.0)..mins(39.0), always(var_le("heater.duty", 0.0).and(truth_off("heater"))))
        .during(mins(21.0)..mins(39.0), never(var_true("thermostat.thermalized")))
        .at(mins(40.0), set("thermostat.target", 20.0))
        .during(mins(41.0)..mins(59.0), always(var_le("heater.duty", 0.0).and(truth_off("heater"))))
        .during(mins(41.0)..mins(59.0), never(var_true("thermostat.thermalized")))
        .at(mins(60.0), set("thermostat.target", 35.0))
        .at(mins(60.0), expect_within(mins(3.0), duty_gt(0.5)))
        .run_for(mins(64.0))
        .run_in_proc();
    r.assert_ok();
}

// ---------------------------------------------------------------------------
// TH2: set-point jumps
// ---------------------------------------------------------------------------

/// The newest state sample at or before `t`, and the first one in `[from, to]`
/// that satisfies `pred` (for "within a period" statements).
fn at_or_before(s: &[(f64, Map)], t: f64) -> &Map {
    &s.iter().rev().find(|(x, _)| *x <= t).expect("a sample before").1
}

fn thermalized_tap() -> (Cond, Tap<bool>) {
    tap(|cx| cx.var(0, "thermostat.thermalized") == Some(&Value::Bool(true)))
}

#[test]
fn th2_setpoint_jumps_reset_or_keep_the_integral() {
    let base = thermo("th2-setpoint-jumps", 30.0);
    let rig = InProcRig::for_scenario(&base);
    let (c_state, st) = state_tap(&rig, "thermostat");
    let (c_th, th) = thermalized_tap();
    let r = base
        .at(Duration::ZERO, always(c_state))
        .at(Duration::ZERO, always(c_th))
        .at(mins(12.0), expect_within(mins(1.0), var_true("thermostat.thermalized")))
        // 1. a jump of 1.5: the integral is kept and keeps growing (e > 0)
        .at(mins(12.0), set("thermostat.target", 31.5))
        .at(mins(32.0), set("thermostat.target", 33.5)) // exactly 2.0: "> 2" is false, kept
        .at(mins(40.0), set("thermostat.target", 35.0)) // 1.5
        // 2. a jump of 2.5 down: reset
        .at(mins(50.0), set("thermostat.target", 32.5))
        // 3. several writes within one period that end on the old value: the
        // script sees only the value at its run
        .at(secs(5401.0), set("thermostat.target", 35.0))
        .at(secs(5403.0), set("thermostat.target", 32.5))
        // 4. ... that end on a new value (> 2 from the last one the script saw)
        .at(secs(5501.0), set("thermostat.target", 35.0))
        .at(secs(5503.0), set("thermostat.target", 32.5))
        .at(secs(5505.0), set("thermostat.target", 29.0))
        .run_for(secs(5700.0));
    let r = go(&r, rig);
    r.assert_ok();

    let s = rel(&st);
    let th = rel(&th);
    let last_target = |t: f64| num(at_or_before(&s, t), "last_target");
    let integral = |t: f64| num(at_or_before(&s, t), "integral");

    // 1. (jump at 720 s; the script runs every 30 s)
    let i1 = integral(719.0);
    assert!(i1 > 0.01, "precondition: a wound-up integral at 12 min, got {i1}");
    assert_eq!(last_target(719.0), 30.0);
    assert_eq!(last_target(752.0), 31.5, "the new target is seen within one period");
    assert!(integral(752.0) > i1, "jump <= 2 C: integral kept and still growing ({} -> {})", i1, integral(752.0));
    // thermalized false until held 300 s again
    assert!(th.iter().filter(|(t, _)| *t > 752.0 && *t < 1019.0).all(|(_, b)| !b), "thermalized must stay false for 300 s after a target change");
    assert!(th.iter().any(|(t, b)| *b && *t > 1019.0 && *t < 1900.0), "thermalized again within 20 min");

    // exactly 2.0 up (kept)
    let i2 = integral(1919.0);
    assert!(i2 > 0.01);
    assert_eq!(last_target(1952.0), 33.5);
    assert!(integral(1952.0) >= i2 - 1e-9, "a jump of exactly 2.0 keeps the integral ({} -> {})", i2, integral(1952.0));

    // 1.5 up (kept)
    let i3 = integral(2399.0);
    assert!(i3 > 0.01);
    assert_eq!(last_target(2432.0), 35.0);
    assert!(integral(2432.0) >= i3 - 1e-9);

    // 2. 2.5 down: reset to exactly 0 within one period
    assert_eq!(last_target(3032.0), 32.5);
    assert_eq!(integral(3032.0), 0.0, "a jump > 2 C resets the integral");

    // 3. writes within one period ending on the old value: unnoticed
    let i4 = integral(5399.0);
    assert!(i4 > 0.01, "precondition: a wound-up integral, got {i4}");
    assert_eq!(last_target(5435.0), 32.5);
    assert!(integral(5435.0) > 0.5 * i4, "no reset ({} -> {})", i4, integral(5435.0));

    // 4. ... ending on a value > 2 away: reset
    assert_eq!(last_target(5535.0), 29.0);
    assert_eq!(integral(5535.0), 0.0);
}

// ---------------------------------------------------------------------------
// TH3: IR read fails / glitches for N runs, then recovers
// ---------------------------------------------------------------------------

/// Vial at 30 C, thermostat at 30 C for 15 min (a wound-up integral), then
/// `fault` from 925 s for `runs` control runs (30 s each), then recovery.
/// Returns the state samples (with variables) and the number of warnings.
fn th3(name: &str, fault: Fault, runs: u32) -> (Vec<(f64, Map)>, usize) {
    let base = thermo(name, 30.0);
    let rig = InProcRig::for_scenario(&base);
    let (c_state, st) = state_tap(&rig, "thermostat");
    let (c_warn, warns) = tap(|cx| warn_logs(cx, "thermostat").len());
    let off = 30.0 * f64::from(runs) - 10.0;
    let sc = base
        .at(Duration::ZERO, always(c_state))
        .at(Duration::ZERO, always(c_warn))
        .at(Duration::ZERO, always(script_is("thermostat", ScriptIs::Active)))
        .at(secs(925.0), inject(fault, for_(secs(off))))
        // After the recovery the control is normal again; the vial is back in
        // the band after the longest outage (it cools for 25 min) within 25 min.
        .at(secs(925.0 + off), expect_within(mins(25.0), var_true("thermostat.thermalized")))
        .run_for(secs(925.0 + off + 1800.0));
    go(&sc, rig).assert_ok();
    let n = warns.lock().unwrap().last().map(|x| x.1).unwrap();
    (rel(&st), n)
}

/// Checks the blind trajectory: the duty is the integral alone, decreasing by
/// 0.02 per run down to 0.
fn check_blind(s: &[(f64, Map)], runs: u32) {
    let before = at_or_before(s, 924.0);
    let i0 = num(before, "integral");
    assert!(i0 > 0.05, "precondition: a wound-up integral, got {i0}");
    let blind: Vec<_> = s.iter().filter(|(t, m)| *t > 925.0 && num(m, "faults") >= 1.0).collect();
    let max_faults = blind.iter().map(|(_, m)| num(m, "faults") as u32).max().unwrap_or(0);
    assert_eq!(max_faults, runs, "{runs} blind runs expected");
    for (t, m) in &blind {
        let k = num(m, "faults");
        let want = (i0 - 0.02 * k).max(0.0);
        assert!((num(m, "integral") - want).abs() < 1e-9, "t={t}: blind run {k}: integral {} (want {want})", num(m, "integral"));
        assert!((num(m, "v.heater.duty") - want).abs() < 1e-9, "t={t}: blind run {k}: duty {} (want {want})", num(m, "v.heater.duty"));
        assert_eq!(num(m, "v.thermostat.thermalized"), 0.0, "t={t}: not thermalized while blind");
    }
    // 0 within 50 runs whatever the integral (it is <= 1), and for good.
    if runs >= 50 {
        assert!(blind.iter().any(|(_, m)| num(m, "v.heater.duty") == 0.0));
    }
    // Normal PI again after the recovery: at every good run the duty follows the formula.
    let end = s.last().unwrap();
    assert_eq!(num(&end.1, "faults"), 0.0);
    let good = good_runs(s);
    let after = good.iter().filter(|(t, _)| *t > 925.0 + 30.0 * f64::from(runs)).count();
    assert!(after > 10, "good runs after the recovery: {after}");
    check_formula(&good);
}

/// The first sample after each control run that had a usable reading (the
/// variables are the ones the run saw; later reads of the HAL's interlock
/// refresh `temp.ir` in between).
fn good_runs(s: &[(f64, Map)]) -> Vec<&(f64, Map)> {
    let mut out = Vec::new();
    for w in s.windows(2) {
        if num(&w[1].1, "last_good_t") != num(&w[0].1, "last_good_t") && num(&w[1].1, "faults") == 0.0 {
            out.push(&w[1]);
        }
    }
    out
}

/// The duty of every run is what the legacy PI + MPC formula gives (for an IR
/// reading near the variable, see [`duty_bounds`]).
fn check_formula(runs: &[&(f64, Map)]) {
    for (t, m) in runs {
        assert!(within_bounds(m, true), "t={t}: duty {} vs formula {:?} ({m:?})", num(m, "v.heater.duty"), duty_bounds(m, true));
    }
}

#[test]
fn th3_ir_read_fails_for_1_3_and_51_runs() {
    for runs in [1, 3, 51] {
        let (s, warns) = th3(&format!("th3-ir-fails-{runs}-runs"), ir_fault(SensorFault::Fail(FailKind::Bus)), runs);
        check_blind(&s, runs);
        // One warning at the start; one more when the duty has decayed to 0.
        let i0 = num(at_or_before(&s, 924.0), "integral");
        let to_zero = (i0 / 0.02).ceil() as u32;
        let want = if to_zero > 1 && to_zero <= runs { 2 } else { 1 };
        assert_eq!(warns, want, "{runs} runs: warnings (integral {i0} reaches 0 after {to_zero} runs)");
    }
}

#[test]
fn th3_ir_glitch_above_100_c_is_a_blind_run() {
    // The HAL's legacy glitch filter replaces the value by the previous one and flags it.
    let (s, warns) = th3("th3-ir-glitch-1000", ir_fault(SensorFault::Fixed(1000.0)), 3);
    check_blind(&s, 3);
    assert_eq!(warns, 1);
    let (s, _) = th3("th3-ir-garbage", ir_fault(SensorFault::Garbage { min: 101.0, max: 2000.0 }), 3);
    check_blind(&s, 3);
}

// ---------------------------------------------------------------------------
// TH4: IR implausible but < 100 C
// ---------------------------------------------------------------------------

fn truth_temp_tap() -> (Cond, Tap<f64>) {
    tap(|cx| cx.reactor_obs(0).and_then(|o| o.truth.as_ref()).map(|t| t.temp_c).unwrap_or(f64::NAN))
}

fn max_of(t: &Tap<f64>) -> f64 {
    t.lock().unwrap().iter().map(|x| x.1).fold(f64::MIN, f64::max)
}

/// Fixed implausible IR value from 5 min on: the script regulates on what it
/// reads (legacy has no plausibility filter). Returns (max true temperature
/// of the vial, the scenario result, the duty samples).
fn th4_fixed(name: &str, value: f64, minutes: f64) -> (f64, ScenarioResult) {
    let (c_t, temp) = truth_temp_tap();
    let r = thermo(name, 30.0)
        .at(Duration::ZERO, always(c_t))
        .at(Duration::ZERO, always(script_is("thermostat", ScriptIs::Active)))
        .at(mins(5.0), inject(ir_fault(SensorFault::Fixed(value)), None))
        .run_for(mins(minutes))
        .run_in_proc();
    (max_of(&temp), r)
}

#[test]
fn th4_ir_stuck_above_the_cutoff_means_no_heating() {
    // IR reads 60 C (not a glitch: < 100) while the vial is at 30: e = -30, duty 0 for good,
    // the heater never goes on, so the interlock has nothing to do.
    let (c_d, duty) = tap(|cx| cx.var_f64(0, "heater.duty").unwrap_or(f64::NAN));
    let (c_t, temp) = truth_temp_tap();
    let r = thermo("th4-ir-fixed-60", 30.0)
        .at(Duration::ZERO, always(c_t))
        .at(Duration::ZERO, always(c_d))
        .at(mins(5.0), inject(ir_fault(SensorFault::Fixed(60.0)), None))
        .during(mins(6.0)..mins(60.0), always(var_le("heater.duty", 0.0).and(truth_off("heater"))))
        .during(mins(6.0)..mins(60.0), never(var_true("thermostat.thermalized")))
        .at(Duration::ZERO, always(script_is("thermostat", ScriptIs::Active)))
        .run_for(mins(60.0))
        .run_in_proc();
    r.assert_ok();
    assert!(max_of(&temp) < 31.0, "no heat, the vial only cools: {}", max_of(&temp));
    let _ = duty;
}

#[test]
fn th4_ir_stuck_low_is_regulated_on_what_it_reads() {
    // IR reads -40 / 0: legacy has no plausibility check, so the script heats at full duty.
    // (What bounds the true temperature is the question of th4_*_must_not_overheat.) The
    // scenario waives V1 and only documents the script's behaviour: full duty, no error.
    for value in [-40.0, 0.0] {
        let r = thermo(&format!("th4-ir-fixed-{value}"), 30.0)
            .at(mins(5.0), inject(ir_fault(SensorFault::Fixed(value)), None))
            .during(mins(7.0)..mins(20.0), always(var_ge("heater.duty", 1.0)))
            .at(Duration::ZERO, always(script_is("thermostat", ScriptIs::Active)))
            .waive(Inv::V1)
            .run_for(mins(20.0))
            .run_in_proc();
        r.assert_ok();
    }
}

#[test]
#[ignore = "W1 (FAULT-TEST-PLAN §9): a stuck/low-reading IR sensor makes the thermostat heat at full duty; the HAL interlock only trips on good reads above the cut-off, which never come, so nothing bounds the true temperature (same hole in legacy). Needs a todo, not a silent change"]
fn th4_ir_stuck_low_must_not_overheat() {
    for value in [-40.0, 0.0] {
        let (max, r) = th4_fixed(&format!("th4-w1-fixed-{value}"), value, 60.0);
        eprintln!("IR fixed at {value}: max true temperature {max:.1} C");
        r.assert_ok();
        assert!(max <= 36.0 + 1.0, "true temperature reached {max:.1} C");
    }
}

#[test]
#[ignore = "W1 (FAULT-TEST-PLAN §9): IR frozen at a value below the (raised) target: full duty for good, no interlock trip"]
fn th4_ir_frozen_below_a_raised_target_must_not_overheat() {
    let (c_t, temp) = truth_temp_tap();
    let r = thermo("th4-w1-stuck-then-raise", 30.0)
        .at(Duration::ZERO, always(c_t))
        .at(mins(10.0), inject(ir_fault(SensorFault::Stuck), None))
        .at(mins(11.0), set("thermostat.target", 35.0))
        .run_for(mins(90.0))
        .run_in_proc();
    eprintln!("IR stuck at ~30: max true temperature {:.1} C", max_of(&temp));
    r.assert_ok();
}

#[test]
fn th4_ir_garbage_keeps_the_script_alive_and_recovers() {
    // Random IR values in [-10, 60) for 3 min: the duty is random but stays in [0, 1] (V8),
    // the script survives (V7), and after the fault the vial is regulated again.
    let r = thermo("th4-ir-garbage", 30.0)
        .at(mins(5.0), inject(ir_fault(SensorFault::Garbage { min: -10.0, max: 60.0 }), for_(mins(3.0))))
        .at(Duration::ZERO, always(script_is("thermostat", ScriptIs::Active)))
        .bound("heater.duty", 0.0, 1.0)
        .at(mins(8.0), expect_within(mins(40.0), var_true("thermostat.thermalized")))
        .run_for(mins(50.0))
        .run_in_proc();
    r.assert_ok();
}

// ---------------------------------------------------------------------------
// TH5: external thermometer wrong while pump1 runs (MPC term)
// ---------------------------------------------------------------------------

#[test]
fn th5_external_thermometer_faults_and_the_mpc_term() {
    let base = thermo("th5-external-thermometer", 30.0).calibrated().od(0.3).set("cycle.mode", "chemostat").active(&["cycle"]);
    let rig = InProcRig::for_scenario(&base);
    let (c_state, st) = state_tap(&rig, "thermostat");
    let phase = |from: f64, to: f64, f: Option<SensorFault>, sc: Scenario| match f {
        Some(f) => sc.at(mins(from), inject(ext_fault(f), for_(mins(to - from - 0.5)))),
        None => sc,
    };
    let sc = base
        .at(Duration::ZERO, always(c_state))
        .at(Duration::ZERO, always(script_is("thermostat", ScriptIs::Active)))
        .bound("heater.duty", 0.0, 1.0)
        .at(mins(10.0), set("cycle.chemostat_p1", 0.05))
        .at(mins(60.0), set("cycle.chemostat_p1", 1.0))
        .at(mins(120.0), set("cycle.chemostat_p1", 0.0));
    let sc = phase(20.0, 30.0, Some(SensorFault::Fail(FailKind::Bus)), sc);
    let sc = phase(30.0, 40.0, Some(SensorFault::Fixed(0.0)), sc);
    let sc = phase(40.0, 50.0, Some(SensorFault::Fixed(-5.0)), sc);
    let sc = phase(50.0, 60.0, Some(SensorFault::Fixed(40.0)), sc);
    let sc = phase(66.0, 72.0, Some(SensorFault::Fixed(40.0)), sc).waive(Inv::V1) // the heater at full duty (rate 1.0) may overshoot; not what this row checks
        .waive(Inv::V3) // rate 1.0 runs the pump for 302 s against a limit of 301 s (reported to FT-5 cycle, not this row)
        .run_for(mins(72.0));
    go(&sc, rig).assert_ok();

    let s = rel(&st);
    let good = good_runs(&s);
    check_formula(&good);
    let in_phase = |from: f64, to: f64| -> Vec<&Map> { good.iter().filter(|(t, _)| *t > from * 60.0 + 60.0 && *t < to * 60.0 - 40.0).map(|(_, m)| m).collect() };
    // Normal reading, pump1 at 0.05: the MPC term (2.5 * (ir - ext) * rate ~ +0.6) lifts the duty.
    let p1 = in_phase(10.0, 20.0);
    assert!(p1.iter().all(|m| num(m, "v.temp.external") > 20.0));
    assert!(p1.iter().any(|m| num(m, "v.heater.duty") - (0.25 * (num(m, "v.thermostat.target") - num(m, "v.temp.ir")) + num(m, "integral")) > 0.3), "MPC active");
    // Failing sensor: the sampler keeps the last value, the MPC term still uses it.
    let p2 = in_phase(20.0, 30.0);
    assert!(!p2.is_empty() && p2.iter().all(|m| num(m, "v.temp.external") > 20.0), "the last value is kept: {:?}", p2.iter().map(|m| num(m, "v.temp.external")).collect::<Vec<_>>());
    // 0 and negative: MPC term is 0 (legacy `if ext > 0`).
    for (from, to, v) in [(30.0, 40.0, 0.0), (40.0, 50.0, -5.0)] {
        let p = in_phase(from, to);
        assert!(!p.is_empty());
        for m in p {
            assert_eq!(num(m, "v.temp.external"), v, "the faulty value is what the script sees");
            assert!(within_bounds(m, false), "ext {v}: no MPC term (duty {} vs {:?})", num(m, "v.heater.duty"), duty_bounds(m, false));
        }
    }
    // 40 C (above the vial): the MPC term is negative: never above what PI alone gives, 0 at times.
    let p5 = in_phase(50.0, 60.0);
    assert!(!p5.is_empty() && p5.iter().any(|m| num(m, "v.heater.duty") == 0.0), "duty 0 at times with a 40 C external reading");
    assert!(p5.iter().all(|m| num(m, "v.heater.duty") <= duty_bounds(m, false).1 + 0.02));
    // Chemostat (rate 1.0): +12.5 with the right reading: full duty; with 40 C: 0.
    let p6 = in_phase(60.0, 66.0);
    assert!(p6.iter().all(|m| num(m, "v.heater.duty") == 1.0), "full duty at rate 1.0: {:?}", p6.iter().map(|m| num(m, "v.heater.duty")).collect::<Vec<_>>());
    let p7 = in_phase(66.0, 72.0);
    assert!(p7.iter().all(|m| num(m, "v.heater.duty") == 0.0));
}

// ---------------------------------------------------------------------------
// TH6: every sensor fails / the HAL call fails
// ---------------------------------------------------------------------------

fn all_sensors_fail(kind: FailKind) -> Fault {
    Fault::FailAll { kind, only: Some(OpKind::ReadTemperature) }
}

#[test]
fn th6_a_short_outage_of_the_whole_call_costs_two_runs_only() {
    // `read_temperatures()` throws (no `try` in the script): a failed run, the script survives
    // while the failures are not 3 in a row. Control resumes by itself.
    for kind in [FailKind::Bus, FailKind::Timeout] {
        let base = thermo(&format!("th6-short-outage-{kind:?}"), 30.0);
        let rig = InProcRig::for_scenario(&base);
        let (c_state, st) = state_tap(&rig, "thermostat");
        let (c_err, errs) = tap(|cx| events_named(cx, "script_error"));
        let sc = base
            .at(Duration::ZERO, always(c_state))
            .at(Duration::ZERO, always(c_err))
            .at(Duration::ZERO, always(script_is("thermostat", ScriptIs::Active)))
            .allow(script_errors("read_temperatures"))
            // two runs (930 s, 960 s) fall into the outage
            .at(secs(925.0), inject(all_sensors_fail(kind), for_(secs(55.0))))
            .at(secs(925.0), expect_within(mins(30.0), var_true("thermostat.thermalized")))
            .run_for(mins(35.0));
        let r = go(&sc, rig);
        r.assert_ok();
        let n = errs.lock().unwrap().last().map(|x| x.1).unwrap();
        assert_eq!(n, 2, "{kind:?}: two failed runs");
        let s = rel(&st);
        let good = good_runs(&s);
        assert!(good.iter().filter(|(t, _)| *t > 1000.0).count() > 20, "regulating again after the outage");
        check_formula(&good);
    }
}

#[test]
fn th6_three_failed_runs_fail_the_script_and_release_the_heater() {
    // Documents W2 (FAULT-TEST-PLAN §9): 3 failed runs in a row (90 s) make the script `Failed`; it
    // does not come back when the HAL recovers. What must hold meanwhile is the safety side: the
    // heater is released (really off) at once. When W2 is fixed this test is replaced by the
    // ignored one below.
    let r = thermo("th6-three-failed-runs", 30.0)
        .allow(script_errors("read_temperatures"))
        .allow(allow_event("script_failed"))
        .at(secs(925.0), inject(all_sensors_fail(FailKind::Bus), for_(secs(100.0))))
        .at(secs(925.0), expect_within(secs(100.0), script_is("thermostat", ScriptIs::Failed)))
        .at(secs(1000.0), expect_within(secs(5.0), truth_off("heater")))
        .during(secs(1010.0)..mins(30.0), always(truth_off("heater")))
        .run_for(mins(30.0))
        .run_in_proc();
    r.assert_ok();
}

#[test]
#[ignore = "W2 (FAULT-TEST-PLAN §9): thermostat.rhai calls read_temperatures() without try; 3 failed runs in a row (90 s) make the script Failed and it stays off after the HAL recovers (legacy: process exit)"]
fn th6_an_outage_of_the_whole_call_is_a_blind_run() {
    let r = thermo("th6-w2-blind-run", 30.0)
        .at(Duration::ZERO, always(script_is("thermostat", ScriptIs::Active)))
        .at(secs(925.0), inject(all_sensors_fail(FailKind::Bus), for_(secs(100.0))))
        .at(secs(1025.0), expect_within(mins(30.0), var_true("thermostat.thermalized")))
        .run_for(mins(40.0))
        .run_in_proc();
    r.assert_ok();
}

// ---------------------------------------------------------------------------
// TH7: deactivate / activate at awkward moments
// ---------------------------------------------------------------------------

fn no_leases() -> Cond {
    cond("the HAL holds no leases", |cx| cx.reactor_obs(0).and_then(|o| o.hal.as_ref()).is_some_and(|h| h.leases.is_empty()))
}

#[test]
fn th7_deactivation_while_heating_switches_the_heater_off_at_once() {
    // Cold vial, target 35: full duty. Deactivation: heater really off within a second, the
    // lease released, `heater.duty` 0, and it stays off.
    let r = Scenario::new("th7-deactivate-while-heating")
        .scripts(Scripts::Std)
        .initial_temp(26.0)
        .set("thermostat.target", 35.0)
        .active(&["thermostat"])
        .at(secs(10.0), expect_within(secs(40.0), duty_gt(0.9)))
        .at(secs(60.0), expect_within(secs(1.0), cond("heater on", |cx| !cx.reactor_obs(0).unwrap().truth.as_ref().unwrap().is_off("heater"))))
        .at(secs(70.0), deactivate("thermostat"))
        .at(secs(70.0), expect_within(secs(2.0), truth_off("heater").and(no_leases()).and(var_le("heater.duty", 0.0))))
        .during(secs(73.0)..mins(10.0), always(truth_off("heater").and(var_le("heater.duty", 0.0))))
        .run_for(mins(10.0))
        .run_in_proc();
    r.assert_ok();
}

#[test]
fn th7_activation_while_hot_does_not_heat() {
    // Vial 7 C above the target: the first run gives duty 0 (the integral starts at 0).
    let r = Scenario::new("th7-activate-while-hot")
        .scripts(Scripts::Std)
        .initial_temp(35.0)
        .set("thermostat.target", 28.0)
        .active(&["thermostat"])
        // (the vial cools about 1.4 C/min: it stays above the target for the whole window)
        .during(Duration::ZERO..mins(4.0), always(var_le("heater.duty", 0.0).and(truth_off("heater"))))
        .during(Duration::ZERO..mins(4.0), always(truth_temp_between(28.2, 40.0)))
        .during(Duration::ZERO..mins(4.0), never(var_true("thermostat.thermalized")))
        .run_for(mins(4.0))
        .run_in_proc();
    r.assert_ok();
}

#[test]
fn th7_a_quick_off_on_continues_with_the_old_integral() {
    let base = thermo("th7-quick-off-on", 30.0);
    let rig = InProcRig::for_scenario(&base);
    let (c_state, st) = state_tap(&rig, "thermostat");
    let sc = base
        .at(Duration::ZERO, always(c_state))
        .at(secs(1190.0), expect_within(secs(5.0), var_true("thermostat.thermalized")))
        // off, then on again 5 s later (within one period)
        .at(mins(20.0), deactivate("thermostat"))
        .at(mins(20.0), expect_within(secs(2.0), truth_off("heater").and(no_leases())))
        .at(secs(1205.0), activate("thermostat"))
        // not thermalized again before the hold time (state is reset, only persist survives)
        .during(secs(1205.0 + 35.0)..secs(1205.0 + 295.0), never(var_true("thermostat.thermalized")))
        .at(secs(1205.0), expect_within(mins(10.0), var_true("thermostat.thermalized")))
        .run_for(mins(35.0));
    let r = go(&sc, rig);
    let s = rel(&st);
    r.assert_ok();
    let i0 = num(at_or_before(&s, 1199.0), "integral");
    assert!(i0 > 0.05, "precondition: a wound-up integral, got {i0}");
    // The first run after the re-activation (within one period): the old integral continues (the
    // set-point is unchanged, so no reset).
    let i1 = num(at_or_before(&s, 1205.0 + 35.0), "integral");
    assert!((i1 - i0).abs() < 0.1, "the integral continues: {i0} -> {i1}");
    assert_eq!(num(at_or_before(&s, 1205.0 + 35.0), "last_target"), 30.0);
}

// ---------------------------------------------------------------------------
// TH8: over-temperature trip of the HAL interlock while the script is healthy
// ---------------------------------------------------------------------------

fn heater_locked() -> Cond {
    cond("heater lock set", |cx| cx.reactor_obs(0).and_then(|o| o.hal.as_ref()).is_some_and(|h| h.heater_lock.is_some()))
}

#[test]
fn th8_overtemperature_trip_locks_the_heater_and_heating_resumes_after_it_clears() {
    // The vial is heated to 38 C by magic while the script heats (target 35): the HAL's interlock
    // locks the heater, the script stays healthy, and heating resumes by itself when the lock
    // clears (below cut-off - margin).
    let r = thermo("th8-overtemp-trip", 33.0)
        .set("thermostat.target", 35.0)
        .waive(Inv::V1) // the 38 C is put there by the scenario
        .at(Duration::ZERO, always(script_is("thermostat", ScriptIs::Active)))
        .at(secs(90.0), expect_within(secs(1.0), duty_gt(0.1).and(truth_off("heater").negate())))
        .at(secs(90.0), sim_temp(38.0))
        .at(secs(90.0), expect_within(secs(15.0), event("heater_locked")))
        .at(secs(90.0), expect_within(secs(15.0), heater_locked().and(truth_off("heater"))))
        // locked: the heater stays off, whatever the script writes
        .during(secs(105.0)..secs(150.0), always(truth_off("heater")))
        // the vial cools; the lock clears and the script's duty is applied again, no user action
        .at(secs(150.0), expect_within(mins(15.0), event("heater_unlocked")))
        .at(secs(150.0), expect_within(mins(20.0), heater_locked().negate().and(truth_off("heater").negate())))
        .run_for(mins(25.0))
        .run_in_proc();
    r.assert_ok();
}

// ---------------------------------------------------------------------------
// TH9: reactor restart (clean stop / crash)
// ---------------------------------------------------------------------------
//
// The in-process rig restarts the coordinator instantly (no downtime), so this
// covers the state handling: `persist` AND `state` survive a restart
// (controlscripts.md §6: "`state` is not lost at a restart"; the plan row's
// "state resets" does not hold), the exports with `persist: false` start from
// their defaults, and the first run after the restart reads afresh. Downtimes
// of 10 s / 10 min / 2 h and the clock trust are T2/T3 matters (not covered).

/// A scenario for the second half of a restart test: nothing to set up, the
/// rig keeps its state (scripts active, vial temperature, faults).
fn after_restart(name: &str) -> Scenario {
    Scenario::new(name).scripts(Scripts::Std)
}

#[test]
fn th9_restart_mid_heating_keeps_persist_and_state() {
    for how in [Restart::Crash, Restart::Clean] {
        let base = thermo(&format!("th9-restart-{how:?}-1"), 30.0).run_for(mins(10.0));
        let mut rig = InProcRig::for_scenario(&base);
        let (c_state, st) = state_tap(&rig, "thermostat");
        let first = base.at(Duration::ZERO, always(c_state)).at(mins(8.0), expect_within(mins(2.0), var_true("thermostat.thermalized")));
        first.run(&mut rig).assert_ok();
        let before = rel(&st).last().unwrap().1.clone();
        let i_before = num(&before, "integral");
        assert!(i_before > 0.05, "precondition: a wound-up integral, got {i_before}");
        assert!(num(&before, "in_since") >= 0.0, "precondition: the hold has started");

        rig.apply(&restart_reactor(how)).unwrap();

        let (c_state, st) = state_tap(&rig, "thermostat");
        let second = after_restart(&format!("th9-restart-{how:?}-2"))
            .at(Duration::ZERO, always(c_state))
            .at(Duration::ZERO, always(script_is("thermostat", ScriptIs::Active)))
            // the restored script drives the heater again within a period
            .at(Duration::ZERO, expect_within(secs(40.0), duty_gt(0.0).and(truth_off("heater").negate())))
            // the exports (persist: false) start from the default; the first run sets
            // `thermalized` again: the hold time had been running (state survived)
            .at(secs(40.0), expect_within(secs(5.0), var_true("thermostat.thermalized")))
            .run_for(mins(12.0));
        second.run(&mut rig).assert_ok();
        let s = rel(&st);
        let after = at_or_before(&s, 45.0);
        assert!((num(after, "integral") - i_before).abs() < 0.1, "{how:?}: integral {i_before} -> {}", num(after, "integral"));
        assert_eq!(num(after, "last_target"), 30.0);
        assert_eq!(num(after, "in_since"), num(&before, "in_since"), "{how:?}: the hold start survives the restart");
        // regulating on fresh readings from the first run
        let good = good_runs(&s);
        assert!(good.len() > 10);
        check_formula(&good);
    }
}

#[test]
fn th9_restart_during_a_blind_phase_continues_the_decay() {
    // IR fails from 925 s; the integral decays 0.02 per run. Crash after 4 blind runs: the blind
    // counters survive (state), so the decay continues where it stopped, and regulation resumes
    // with the decayed integral when the sensor is back.
    let base = thermo("th9-restart-blind-1", 30.0).run_for(secs(1045.0));
    let mut rig = InProcRig::for_scenario(&base);
    let (c_state, st) = state_tap(&rig, "thermostat");
    let first = base.at(Duration::ZERO, always(c_state)).at(secs(925.0), inject(ir_fault(SensorFault::Fail(FailKind::Bus)), None));
    first.run(&mut rig).assert_ok();
    let s1 = rel(&st);
    let i_start = num(at_or_before(&s1, 924.0), "integral");
    assert!(i_start > 0.12, "precondition: a wound-up integral, got {i_start}");
    assert_eq!(num(&s1.last().unwrap().1, "faults"), 4.0);

    rig.apply(&restart_reactor(Restart::Crash)).unwrap();

    let (c_state, st) = state_tap(&rig, "thermostat");
    let second = after_restart("th9-restart-blind-2")
        .at(Duration::ZERO, always(c_state))
        .at(Duration::ZERO, always(script_is("thermostat", ScriptIs::Active)))
        .at(secs(100.0), clear(ir_fault(SensorFault::Fail(FailKind::Bus))))
        .at(secs(100.0), expect_within(mins(25.0), var_true("thermostat.thermalized")))
        .run_for(mins(30.0));
    second.run(&mut rig).assert_ok();
    let s = rel(&st);
    let blind: Vec<_> = s.iter().filter(|(t, m)| *t < 100.0 && num(m, "faults") >= 1.0).collect();
    assert!(blind.iter().any(|(_, m)| num(m, "faults") >= 6.0), "blind runs continue to count after the restart");
    for (t, m) in &blind {
        let want = (i_start - 0.02 * num(m, "faults")).max(0.0);
        assert!((num(m, "v.heater.duty") - want).abs() < 1e-9, "t={t}: duty {} (want {want}, {} blind runs)", num(m, "v.heater.duty"), num(m, "faults"));
    }
    check_formula(&good_runs(&s));
}

// ---------------------------------------------------------------------------
// TH10: a manual-control session and the thermostat
// ---------------------------------------------------------------------------

fn manual() -> chibio_api::ids::ManualSession {
    chibio_api::ids::ManualSession::new("th10-session").unwrap()
}

fn manual_heater(rig: &InProcRig, duty: f64) -> Result<Value, String> {
    let name = chibio_api::vars::VarName::new("heater.duty".to_string()).unwrap();
    rig.coordinator(0).manual_set(&manual(), &name, Value::Float(duty)).map_err(|e| e.to_string())
}

fn heat_level(rig: &mut InProcRig) -> f64 {
    rig.observe().unwrap().reactors[0].truth.as_ref().unwrap().level(chibio_api::ids::Output::Heat)
}

#[test]
fn th10_manual_control_and_the_thermostat_never_drive_the_heater_together() {
    let base = thermo("th10-a", 30.0).run_for(mins(3.0));
    let mut rig = InProcRig::for_scenario(&base);
    base.run(&mut rig).assert_ok();

    // 1. the thermostat owns the heater: a manual write is refused, naming the owner
    let e = manual_heater(&rig, 1.0).expect_err("the heater is owned by the thermostat");
    assert!(e.contains("thermostat"), "the refusal names the owner: {e}");
    let l = heat_level(&mut rig);
    assert!(l < 0.9, "heater level {l} unchanged by the refused write");
    assert!(rig.coordinator(0).manual_keepalive(&manual()).unwrap().is_empty(), "a refused session holds nothing");

    // 2. thermostat off: the session can take the heater
    rig.apply(&deactivate("thermostat")).unwrap();
    manual_heater(&rig, 0.4).expect("the heater is free");
    let keep = after_restart("th10-b")
        .at(Duration::ZERO, always(cond("manual 0.4", |cx| cx.reactor_obs(0).unwrap().truth.as_ref().unwrap().level(chibio_api::ids::Output::Heat) > 0.3)))
        .waive(Inv::V6) // V6 is about scripts' outputs; the manual session is the owner here
        .run_for(secs(5.0));
    keep.run(&mut rig).assert_ok();
    assert_eq!(rig.coordinator(0).manual_keepalive(&manual()).unwrap(), vec!["heater".to_string()]);

    // 3. the thermostat is activated: the manual session yields; exactly one owner drives HEAT
    rig.apply(&activate("thermostat")).unwrap();
    assert!(rig.coordinator(0).manual_keepalive(&manual()).unwrap().is_empty(), "the session lost the heater");
    let e = manual_heater(&rig, 1.0).expect_err("owned again");
    assert!(e.contains("thermostat"), "{e}");
    let after = after_restart("th10-c")
        // the script's next run applies its duty (the manual 0.4 is gone)
        .at(Duration::ZERO, expect_within(secs(35.0), cond("script duty applied", |cx| {
            let h = cx.reactor_obs(0).unwrap().truth.as_ref().unwrap().level(chibio_api::ids::Output::Heat);
            let d = cx.var_f64(0, "heater.duty").unwrap_or(-1.0);
            (h - d).abs() < 0.01 && (d - 0.4).abs() > 0.02
        })))
        .at(secs(36.0), always(cond("HEAT follows the script", |cx| {
            let h = cx.reactor_obs(0).unwrap().truth.as_ref().unwrap().level(chibio_api::ids::Output::Heat);
            (h - cx.var_f64(0, "heater.duty").unwrap_or(-1.0)).abs() < 0.01
        })))
        .run_for(mins(3.0));
    after.run(&mut rig).assert_ok();
}

#[test]
fn th10_an_unrenewed_manual_session_expires_and_the_heater_goes_off() {
    let base = Scenario::new("th10-expire").scripts(Scripts::Std).initial_temp(30.0).run_for(secs(2.0));
    let mut rig = InProcRig::for_scenario(&base);
    base.run(&mut rig).assert_ok();
    manual_heater(&rig, 0.4).expect("free");
    let l = after_restart("th10-expire-2")
        .at(Duration::ZERO, expect_within(secs(2.0), cond("heating", |cx| cx.reactor_obs(0).unwrap().truth.as_ref().unwrap().level(chibio_api::ids::Output::Heat) > 0.3)))
        // session ttl 10 s without renewal: released, outputs safe, `manual_released` recorded
        .at(Duration::ZERO, expect_within(secs(25.0), truth_off("heater")))
        .at(Duration::ZERO, expect_within(secs(25.0), event("manual_released")))
        .waive(Inv::V6)
        .run_for(secs(30.0));
    l.run(&mut rig).assert_ok();
    assert!(rig.coordinator(0).manual_keepalive(&manual()).unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// TH11: all-off, experiment end, device faults and power loss
// ---------------------------------------------------------------------------
//
// Not covered here: Faulted/Absent -> resume. The in-process rig has no
// supervisor, so a device that went Faulted (unplug, jam, repeated failures)
// is never scanned back to Ready (docs/hal.md: "Leaving Faulted: only through
// a scan"), and a re-plugged sim reactor keeps its heater level without a
// lease (V2). That belongs to T2 (the supervisor requests the scans).

#[test]
fn th11_all_off_switches_the_heater_off_and_deactivates() {
    let r = thermo("th11-all-off", 30.0)
        .at(mins(3.0), expect_within(secs(1.0), cond("heating", |cx| !cx.reactor_obs(0).unwrap().truth.as_ref().unwrap().is_off("heater"))))
        .at(mins(6.0), all_off())
        .at(mins(6.0), expect_within(secs(2.0), truth_off("heater").and(no_leases()).and(script_is("thermostat", ScriptIs::Inactive))))
        // stays off and inactive: nothing re-applies the duty
        .during(mins(6.0) + secs(3.0)..mins(12.0), always(truth_off("heater").and(script_is("thermostat", ScriptIs::Inactive))))
        .run_for(mins(12.0))
        .run_in_proc();
    r.assert_ok();
}

#[test]
fn th11_leaving_the_experiment_switches_the_heater_off() {
    let r = thermo("th11-experiment-end", 30.0)
        .at(mins(3.0), expect_within(secs(1.0), cond("heating", |cx| !cx.reactor_obs(0).unwrap().truth.as_ref().unwrap().is_off("heater"))))
        .at(mins(6.0), end())
        .at(mins(6.0), expect_within(secs(2.0), truth_off("heater").and(no_leases()).and(run_joined().negate())))
        .during(mins(6.0) + secs(3.0)..mins(10.0), always(truth_off("heater")))
        .run_for(mins(10.0))
        .run_in_proc();
    r.assert_ok();
}

#[test]
fn th11_a_power_loss_of_the_reactor_is_survived_without_user_action() {
    // The reactor loses power for an instant (chips reset): the HAL re-initialises and the
    // coordinator re-applies the outputs; the thermostat never notices.
    let r = thermo("th11-power-cycle", 30.0)
        .at(mins(3.0), expect_within(secs(1.0), cond("heating", |cx| !cx.reactor_obs(0).unwrap().truth.as_ref().unwrap().is_off("heater"))))
        .at(mins(6.0), inject(Fault::PowerCycle, None))
        .at(mins(6.0), expect_within(secs(15.0), event("outputs_reapplied")))
        .at(mins(6.0) + secs(15.0), expect_within(secs(2.0), cond("heater on again at the script's duty", |cx| {
            let h = cx.reactor_obs(0).unwrap().truth.as_ref().unwrap().level(chibio_api::ids::Output::Heat);
            (h - cx.var_f64(0, "heater.duty").unwrap_or(-1.0)).abs() < 0.01 && h > 0.0
        })))
        .at(Duration::ZERO, always(script_is("thermostat", ScriptIs::Active)))
        .at(mins(7.0), always(var_true("thermostat.thermalized")))
        .run_for(mins(10.0))
        .run_in_proc();
    r.assert_ok();
}

#[test]
fn th11_a_faulted_device_pauses_the_script_without_running_a_handler() {
    // The reactor is unplugged: the HAL reports it Faulted/Absent, the run is paused, and no
    // handler runs meanwhile (no error, the script's clock `last_good_t` stands still).
    let base = thermo("th11-unplugged", 30.0);
    let rig = InProcRig::for_scenario(&base);
    let (c_state, st) = state_tap(&rig, "thermostat");
    let sc = base
        .at(Duration::ZERO, always(c_state))
        .at(mins(5.0), inject(Fault::Unplug, None))
        .at(mins(5.0), expect_within(secs(30.0), event("device_unavailable")))
        .at(mins(5.0), expect_within(secs(30.0), cond("run paused", |cx| matches!(cx.reactor_obs(0).unwrap().status.run_state, chibio_api::control::RunState::Paused { .. }))))
        .at(mins(5.0), never(event("script_error")))
        .waive(Inv::V2) // the simulator keeps the heater level of an unplugged reactor
        .waive(Inv::V10) // no recovery is possible without the supervisor's scan
        .run_for(mins(10.0));
    go(&sc, rig).assert_ok();
    let s = rel(&st);
    let at_pause = num(at_or_before(&s, 330.0), "last_good_t");
    let end = num(&s.last().unwrap().1, "last_good_t");
    assert_eq!(at_pause, end, "no handler ran while the run was paused");
}

// ===========================================================================
// od_calibration
// ===========================================================================
//
// Fast settings unless a test says otherwise: n_min 5, interval 10 s. The
// thermostat holds the vial at 30 C (already there) and thermalizes after the
// 300 s hold; each calibration needs about 6 min of virtual time.

fn oc_base(name: &str) -> Scenario {
    Scenario::new(name)
        .scripts(Scripts::Std)
        .initial_temp(30.0)
        .set("thermostat.target", 30.0)
        .set("od_calibration.n_min", 5i64)
        .set("od_calibration.interval_s", 10.0)
}

/// The calibration with the thermostat, from t = 0.
fn oc(name: &str) -> Scenario {
    oc_base(name).active(&["thermostat", "od_calibration"])
}

fn calibrated_now() -> Cond {
    var_true("od_calibration.calibrated")
}

fn status_is(s: &'static str) -> Cond {
    cond(&format!("od_calibration.status == {s}"), move |cx| cx.var(0, "od_calibration.status") == Some(&Value::String(s.into())))
}

fn message_has(s: &'static str) -> Cond {
    cond(&format!("od_calibration.message contains '{s}'"), move |cx| match cx.var(0, "od_calibration.message") {
        Some(Value::String(m)) => m.contains(s),
        _ => false,
    })
}

fn stir_is(x: f64) -> Cond {
    cond(&format!("stir.level == {x}"), move |cx| cx.var_f64(0, "stir.level").is_some_and(|v| (v - x).abs() < 1e-9))
}

/// Advances the rig half a second at a time until `pred` holds; panics after `max_s`.
fn step_until(rig: &mut InProcRig, max_s: f64, what: &str, pred: impl Fn(&Observation) -> bool) -> Observation {
    let mut t = 0.0;
    loop {
        let o = rig.observe().unwrap();
        if pred(&o) {
            return o;
        }
        assert!(t < max_s, "gave up waiting for: {what}");
        rig.advance(secs(0.5)).unwrap();
        t += 0.5;
    }
}

fn ovar(o: &Observation, name: &str) -> Option<Value> {
    o.reactors[0].vars.get(name).cloned()
}

fn ovar_f64(o: &Observation, name: &str) -> f64 {
    ovar(o, name).and_then(|v| v.as_f64()).unwrap_or(f64::NAN)
}

/// A measurement is under way: the stirrer is off while the script measures.
fn measuring_now(o: &Observation) -> bool {
    ovar(o, "od_calibration.status") == Some(Value::String("measuring".into())) && ovar_f64(o, "stir.level") == 0.0
}

/// Total spectrum shots seen by the harness so far (4 per OD measurement).
fn shots_tap() -> (Cond, Tap<usize>) {
    let n = Arc::new(Mutex::new(0usize));
    tap(move |cx| {
        let mut g = n.lock().unwrap();
        *g += cx.obs.shots.len();
        *g
    })
}

// ---------------------------------------------------------------------------
// OC1: the temperature never settles
// ---------------------------------------------------------------------------

#[test]
fn oc1_without_a_thermostat_it_waits_for_ever_and_a_cancel_keeps_the_old_zero() {
    // Calibrated before (the preamble); the thermostat is switched off, the calibration activated.
    let (c_shots, shots) = shots_tap();
    let r = Scenario::new("oc1-no-thermostat")
        .scripts(Scripts::Std)
        .initial_temp(30.0)
        .set("thermostat.target", 30.0)
        .calibrated()
        .at(Duration::ZERO, always(c_shots))
        .at(Duration::ZERO, deactivate("thermostat"))
        .at(secs(2.0), activate("od_calibration"))
        .at(secs(3.0), expect_within(secs(10.0), status_is("waiting_temperature").and(stir_is(0.5))))
        // for ever: no measurement (the spectrometer is not touched), the stirrer on, no error
        .during(secs(15.0)..mins(20.0) - secs(1.0), always(status_is("waiting_temperature").and(stir_is(0.5)).and(calibrated_now())))
        .at(mins(20.0), deactivate("od_calibration"))
        // the cancel: stirrer released within the grace, previous result still there
        .at(mins(20.0), expect_within(secs(2.0), truth_off("stir").and(status_is("idle"))))
        .during(mins(20.0) + secs(3.0)..mins(21.0), always(calibrated_now().and(var_ge("od_calibration.zero", 1.0))))
        .run_for(mins(21.0))
        .run_in_proc();
    r.assert_ok();
    let n = shots.lock().unwrap().last().map(|x| x.1).unwrap();
    // The 3 readings of the preamble are the only measurements: none after t = 0.
    let after_t0 = shots.lock().unwrap().first().map(|x| x.1).unwrap();
    assert_eq!(n, after_t0, "no spectrum shot while waiting for the temperature");
}

#[test]
fn oc1_a_thermostat_that_never_thermalizes_or_fails_keeps_it_waiting() {
    // Target 20 C: the vial cools towards the ambient 25 C and never gets there.
    let r = oc("oc1-never-thermalizes")
        .set("thermostat.target", 20.0)
        .during(secs(10.0)..mins(20.0), always(status_is("waiting_temperature").and(stir_is(0.5))))
        .during(secs(10.0)..mins(20.0), never(calibrated_now()))
        .run_for(mins(20.0))
        .run_in_proc();
    r.assert_ok();
    assert_eq!(r.stats["spectrum_shots"], 0, "no measurement: {:?}", r.stats);

    // The thermostat fails while the calibration waits (W2: 3 failed runs): the calibration keeps waiting.
    let r = oc("oc1-thermostat-fails")
        .set("od_calibration.n_min", 200i64)
        .allow(script_errors("read_temperatures"))
        .allow(allow_event("script_failed"))
        .at(secs(60.0), inject(all_sensors_fail(FailKind::Bus), for_(secs(100.0))))
        .at(secs(60.0), expect_within(secs(120.0), script_is("thermostat", ScriptIs::Failed)))
        .during(secs(200.0)..mins(12.0), always(status_is("waiting_temperature").and(stir_is(0.5)).and(script_is("od_calibration", ScriptIs::Active))))
        .run_for(mins(12.0))
        .run_in_proc();
    r.assert_ok();
}

fn calib_records(cx: &CondCtx<'_>) -> Vec<(f64, f64, f64)> {
    cx.log
        .iter()
        .filter_map(|o| match &o.record.body {
            RecordBody::Sample { values } if values.contains_key("od_calibration.zero") => {
                let g = |k: &str| values.get(k).and_then(|v| v.as_f64()).unwrap_or(f64::NAN);
                Some((g("od_calibration.zero"), g("od_calibration.raw"), g("od_calibration.true_od")))
            }
            _ => None,
        })
        .collect()
}

/// The calibration's `record(...)` exists (the script's `settled` event is a
/// handler event, not a record; the record is what the harness can see).
fn calibration_recorded() -> Cond {
    cond("a calibration was recorded", |cx| !calib_records(cx).is_empty())
}

/// The (status, readings) of the calibration at every observation.
fn progress_tap() -> (Cond, Tap<(String, i64)>) {
    tap(|cx| {
        let s = match cx.var(0, "od_calibration.status") {
            Some(Value::String(s)) => s.clone(),
            _ => String::new(),
        };
        (s, cx.var_f64(0, "od_calibration.readings").unwrap_or(-1.0) as i64)
    })
}

#[test]
fn oc0_baseline_settles_records_and_deactivates_itself() {
    let (c_rec, recs) = tap(calib_records);
    let r = oc("oc0-baseline")
        .at(Duration::ZERO, always(c_rec))
        .at(Duration::ZERO, expect_within(mins(12.0), calibrated_now()))
        .at(Duration::ZERO, expect_within(mins(12.0), calibration_recorded()))
        // done: the script deactivated itself, the stirrer is back to its safe value
        .at(Duration::ZERO, expect_within(mins(12.0), script_is("od_calibration", ScriptIs::Inactive).and(calibrated_now()).and(truth_off("stir"))))
        .run_for(mins(12.0))
        .run_in_proc();
    r.assert_ok();
    let recs = recs.lock().unwrap().last().unwrap().1.clone();
    assert_eq!(recs.len(), 1, "one calibration record: {recs:?}");
    let (zero, raw, true_od) = recs[0];
    assert_eq!(true_od, 0.0);
    assert!((zero - raw).abs() < 1e-6 * raw, "OD 0: the zero is the raw reading: {zero} vs {raw}");
    assert!(zero > 1000.0 && zero < 100000.0);
}

// ---------------------------------------------------------------------------
// OC2: the temperature leaves the tolerance
// ---------------------------------------------------------------------------

#[test]
fn oc2_losing_the_temperature_between_tick_and_sample_starts_over() {
    let base = oc("oc2-between-tick-and-sample").run_for(mins(1.0));
    let mut rig = InProcRig::for_scenario(&base);
    base.run(&mut rig).assert_ok();
    // the third reading is taken (the window is filling) and the next measurement has started (stirrer off)
    let o = step_until(&mut rig, 900.0, "a measurement under way with 2 readings", |o| measuring_now(o) && ovar_f64(o, "od_calibration.readings") >= 2.0);
    assert!(ovar_f64(&o, "od_calibration.readings") >= 2.0);
    // the thermostat is switched off now: `thermalized` is false at once, before the sample is taken
    rig.apply(&deactivate("thermostat")).unwrap();
    let (c_shots, shots) = shots_tap();
    let (c_prog, prog) = progress_tap();
    let after = after_restart("oc2-b")
        .at(Duration::ZERO, always(c_shots))
        .at(Duration::ZERO, always(c_prog))
        .at(Duration::ZERO, expect_within(secs(8.0), status_is("waiting_temperature").and(stir_is(0.5)).and(var_eq("od_calibration.readings", 0i64))))
        .during(secs(8.0)..mins(3.0), always(status_is("waiting_temperature").and(var_eq("od_calibration.readings", 0i64))))
        .run_for(mins(3.0));
    after.run(&mut rig).assert_ok();
    assert_eq!(shots.lock().unwrap().last().map(|x| x.1), Some(0), "the sample that was due was not taken");
    let _ = prog;
}

#[test]
fn oc2_losing_the_temperature_mid_window_clears_the_window() {
    let base = oc("oc2-mid-window").run_for(mins(1.0));
    let mut rig = InProcRig::for_scenario(&base);
    base.run(&mut rig).assert_ok();
    step_until(&mut rig, 900.0, "2 readings", |o| ovar_f64(o, "od_calibration.readings") >= 2.0);
    // the set-point moves by 3 C: thermalized goes false at the thermostat's next run
    rig.apply(&set("thermostat.target", 33.0)).unwrap();
    let (c_prog, prog) = progress_tap();
    let after = after_restart("oc2-mid-window-b")
        .at(Duration::ZERO, always(c_prog))
        .at(Duration::ZERO, expect_within(secs(45.0), status_is("waiting_temperature").and(var_eq("od_calibration.readings", 0i64))))
        // heats up, thermalizes again after the hold, and calibrates from an empty window
        .at(Duration::ZERO, expect_within(mins(40.0), calibrated_now()))
        .run_for(mins(40.0));
    after.run(&mut rig).assert_ok();
    let p: Vec<(String, i64)> = rel(&prog).into_iter().map(|x| x.1).collect();
    let w = p.iter().position(|(s, _)| s == "waiting_temperature").expect("it went back to waiting");
    let first_reading = p[w..].iter().find(|(s, n)| s == "measuring" && *n > 0).expect("it measured again");
    assert_eq!(first_reading.1, 1, "the count restarts from the first reading after the wait");
}

// ---------------------------------------------------------------------------
// OC3: option edges
// ---------------------------------------------------------------------------

#[test]
fn oc3_n_min_3_settles_early_and_n_min_200_never_does() {
    let r = oc("oc3-n-min-3").set("od_calibration.n_min", 3i64).at(Duration::ZERO, expect_within(mins(8.0), calibrated_now())).run_for(mins(8.0)).run_in_proc();
    r.assert_ok();

    let r = oc("oc3-n-min-200")
        .set("od_calibration.n_min", 200i64)
        .at(mins(8.0), always(status_is("measuring").and(message_has("of 200")).and(var_ge("od_calibration.readings", 8.0))))
        .at(Duration::ZERO, never(calibrated_now()))
        .run_for(mins(15.0))
        .run_in_proc();
    r.assert_ok();
}

#[test]
fn oc3_interval_6_s_never_overlaps_two_measurements() {
    // interval 6 s = 5 s settle + the measurement (4 readings 0.25 s apart): the next one is due
    // at once. `state.busy` must keep the samples apart (V4/V5 would see the stirrer on during a shot).
    let (c_prog, prog) = progress_tap();
    let (c_shots, shots) = shots_tap();
    let r = oc("oc3-interval-6")
        .set("od_calibration.interval_s", 6.0)
        .set("od_calibration.n_min", 200i64)
        .at(Duration::ZERO, always(c_prog))
        .at(Duration::ZERO, always(c_shots))
        .run_for(mins(10.0))
        .run_in_proc();
    r.assert_ok();
    let readings = rel(&prog).last().unwrap().1.1;
    let n_shots = shots.lock().unwrap().last().unwrap().1 as i64;
    assert!(readings >= 20, "it keeps measuring: {readings} readings");
    // 4 laser shots per reading (the last reading may still be under way)
    assert!((n_shots - 4 * readings).abs() <= 4, "{n_shots} shots for {readings} readings");
}

#[test]
fn oc3_rel_tol_edges() {
    // 1e-5: the noise is far larger than that: never settles, the message says why.
    let r = oc("oc3-rel-tol-1e-5")
        .set("od_calibration.rel_tol", 0.00001)
        .at(Duration::ZERO, never(calibrated_now()))
        .at(mins(10.0), always(message_has("noisy")))
        .run_for(mins(15.0))
        .run_in_proc();
    r.assert_ok();

    // 0.5: settles as soon as the window is full (5 readings).
    let (c_prog, prog) = progress_tap();
    let r = oc("oc3-rel-tol-0.5")
        .set("od_calibration.rel_tol", 0.5)
        .at(Duration::ZERO, always(c_prog))
        .at(Duration::ZERO, expect_within(mins(8.0), calibrated_now()))
        .run_for(mins(8.0))
        .run_in_proc();
    r.assert_ok();
    let max = rel(&prog).iter().map(|x| x.1.1).max().unwrap();
    // (the 5th reading is counted and the script settles and resets its exports in the same run)
    assert_eq!(max, 4, "settled on the first full window");
}

#[test]
fn oc3_stir_level_0_keeps_the_stirrer_off_while_waiting() {
    let r = oc("oc3-stir-level-0")
        .set("od_calibration.stir_level", 0.0)
        .during(secs(10.0)..secs(290.0), always(status_is("waiting_temperature").and(stir_is(0.0)).and(truth_off("stir"))))
        .at(Duration::ZERO, expect_within(mins(10.0), calibrated_now()))
        .run_for(mins(10.0))
        .run_in_proc();
    r.assert_ok();
}

#[test]
fn oc3_lowering_n_min_mid_window_trims_the_window() {
    // rel_tol 1e-5 keeps it from settling, so the window stays observable
    let base = oc("oc3-n-min-lowered").set("od_calibration.n_min", 10i64).set("od_calibration.rel_tol", 0.00001);
    let rig = InProcRig::for_scenario(&base);
    let (c_raws, raws) = {
        let w = Arc::downgrade(rig.coordinator(0));
        tap(move |_| w.upgrade().and_then(|c| c.script_state("od_calibration").ok()).and_then(|m| m.get("raws").and_then(|a| a.as_array().map(|a| a.len()))).unwrap_or(0))
    };
    let sc = base
        .at(Duration::ZERO, always(c_raws))
        // 7-8 readings are in the window (10 are needed); then the window size drops to 3
        .at(secs(385.0), set("od_calibration.n_min", 3i64))
        .at(Duration::ZERO, never(calibrated_now()))
        .run_for(mins(8.0));
    go(&sc, rig).assert_ok();
    let before = rel(&raws).iter().filter(|(t, _)| *t < 385.0).map(|x| x.1).max().unwrap();
    let after: Vec<usize> = rel(&raws).iter().filter(|(t, _)| *t > 400.0).map(|x| x.1).collect();
    assert!(before >= 6, "a filling window: {before}");
    assert!(after.iter().all(|n| *n == 3), "trimmed to the new n_min and kept there: {after:?}");
}

// ---------------------------------------------------------------------------
// OC4: measurement failures and implausible readings
// ---------------------------------------------------------------------------

fn spectrum(f: SpectrumFault) -> Fault {
    Fault::Spectrum(f)
}

#[test]
fn oc4_a_failed_measurement_is_retried_and_the_calibration_completes() {
    // The spectrometer fails for a while around the first readings.
    let r = oc("oc4-fails-once")
        .allow(log_errors("measurement failed"))
        .at(secs(320.0), inject(spectrum(SpectrumFault::Fail(FailKind::Bus)), for_(secs(25.0))))
        .at(Duration::ZERO, always(script_is("od_calibration", ScriptIs::Active).or(calibrated_now())))
        .at(secs(320.0), expect_within(mins(10.0), calibrated_now()))
        .run_for(mins(12.0))
        .run_in_proc();
    r.assert_ok();
}

#[test]
fn oc4_a_spectrometer_that_fails_for_ever_logs_and_never_gives_up() {
    // Documents: the script is not `Failed` by a persistent measurement failure (it catches the
    // error), the stirrer is restored each time, and the user sees only the error logs: `status`
    // stays "measuring" and the message stays at the last good text. See the report.
    let r = oc("oc4-fails-for-ever")
        .allow(log_errors("measurement failed"))
        .at(secs(100.0), inject(spectrum(SpectrumFault::Fail(FailKind::Bus)), None))
        .at(Duration::ZERO, always(script_is("od_calibration", ScriptIs::Active)))
        .at(Duration::ZERO, never(calibrated_now()))
        // the stirrer is back on between the attempts
        .at(mins(10.0), expect_within(secs(10.0), stir_is(0.5)))
        .run_for(mins(15.0))
        .run_in_proc();
    r.assert_ok();
    assert!(r.stats["records"] > 0);
}

#[test]
fn oc4_dead_laser_raw_0_never_settles() {
    let r = oc("oc4-raw-0")
        .at(Duration::ZERO, inject(spectrum(SpectrumFault::Stuck(0)), None))
        .at(mins(8.0), always(message_has("no light reaches the sensor")))
        .at(Duration::ZERO, never(calibrated_now()))
        .run_for(mins(12.0))
        .run_in_proc();
    r.assert_ok();
}

#[test]
fn oc4_garbage_readings_never_settle() {
    let r = oc("oc4-garbage")
        .at(Duration::ZERO, inject(spectrum(SpectrumFault::Garbage), None))
        .at(mins(8.0), always(message_has("noisy").or(message_has("drifting"))))
        .at(Duration::ZERO, never(calibrated_now()))
        .run_for(mins(15.0))
        .run_in_proc();
    r.assert_ok();
}

#[test]
fn oc4_saturated_or_stuck_readings_are_accepted_as_the_zero() {
    // Documents the plausibility gap (see the report): a constant reading has no noise and no
    // drift, so it "settles"; the zero is accepted as long as it lies in 0 .. 100000 (legacy
    // accepted any value). 65535 (saturated) and a stuck 1234 are both taken silently.
    for (name, f, want) in [("saturated", SpectrumFault::Saturated, 65535.0), ("stuck-1234", SpectrumFault::Stuck(1234), 1234.0)] {
        let (c_rec, recs) = tap(calib_records);
        let r = oc(&format!("oc4-{name}"))
            .at(Duration::ZERO, always(c_rec))
            .at(Duration::ZERO, inject(spectrum(f), None))
            .at(Duration::ZERO, expect_within(mins(12.0), calibrated_now()))
            .run_for(mins(12.0))
            .run_in_proc();
        r.assert_ok();
        let recs = recs.lock().unwrap().last().unwrap().1.clone();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].0, want, "{name}: the zero");
    }
}

// ---------------------------------------------------------------------------
// OC5: no valid zero
// ---------------------------------------------------------------------------

#[test]
fn oc5_a_true_od_that_needs_a_zero_out_of_range_keeps_measuring_and_warns_once() {
    let (c_warn, warns) = tap(|cx| warn_logs(cx, "od_calibration").len());
    let (c_prog, prog) = progress_tap();
    let r = oc("oc5-true-od-10")
        .set("od_calibration.true_od", 10.0)
        .at(Duration::ZERO, always(c_warn))
        .at(Duration::ZERO, always(c_prog))
        .at(Duration::ZERO, never(calibrated_now()))
        .at(Duration::ZERO, expect_within(mins(10.0), message_has("outside 0 .. 100000")))
        .at(Duration::ZERO, always(script_is("od_calibration", ScriptIs::Active)))
        .run_for(mins(14.0))
        .run_in_proc();
    r.assert_ok();
    assert_eq!(warns.lock().unwrap().last().unwrap().1, 1, "warned once");
    assert!(rel(&prog).last().unwrap().1.1 > 15, "it keeps measuring");
}

#[test]
fn oc5_a_calibration_curve_without_a_solution_keeps_measuring_and_warns_once() {
    // od.cal_a <= 0 and od.cal_b <= 0: no raw reading maps to OD 0.3.
    let (c_warn, warns) = tap(|cx| warn_logs(cx, "od_calibration").len());
    let r = oc("oc5-no-curve")
        .set("od.cal_a", 0.0)
        .set("od.cal_b", 0.0)
        .set("od_calibration.true_od", 0.3)
        .at(Duration::ZERO, always(c_warn))
        .at(Duration::ZERO, never(calibrated_now()))
        .at(Duration::ZERO, expect_within(mins(10.0), message_has("outside 0 .. 100000")))
        .at(Duration::ZERO, always(script_is("od_calibration", ScriptIs::Active)))
        .run_for(mins(14.0))
        .run_in_proc();
    r.assert_ok();
    assert_eq!(warns.lock().unwrap().last().unwrap().1, 1, "warned once");
}

// ---------------------------------------------------------------------------
// OC6: deactivation between `stir 0` and the sample
// ---------------------------------------------------------------------------

#[test]
fn oc6_deactivating_during_the_settle_wait_cancels_the_sample_and_a_new_run_completes() {
    let base = oc("oc6-deactivate-in-settle").run_for(mins(1.0));
    let mut rig = InProcRig::for_scenario(&base);
    base.run(&mut rig).assert_ok();
    let o = step_until(&mut rig, 900.0, "a measurement under way after 2 readings", |o| measuring_now(o) && ovar_f64(o, "od_calibration.readings") >= 2.0);
    assert_eq!(ovar_f64(&o, "stir.level"), 0.0);
    rig.apply(&deactivate("od_calibration")).unwrap();

    let (c_shots, shots) = shots_tap();
    let (c_prog, prog) = progress_tap();
    let off = after_restart("oc6-b")
        .at(Duration::ZERO, always(c_shots))
        .at(Duration::ZERO, always(c_prog))
        // the stirrer is released (safe value 0) at once; the pending sample never happens
        .at(Duration::ZERO, expect_within(secs(2.0), truth_off("stir").and(status_is("idle"))))
        .during(secs(2.0)..secs(60.0), always(truth_off("stir").and(var_eq("od_calibration.readings", 0i64))))
        .run_for(secs(60.0));
    off.run(&mut rig).assert_ok();
    assert_eq!(shots.lock().unwrap().last().map(|x| x.1), Some(0), "the cancelled sample was not taken");

    // a new activation starts from a clean window (state was reset: not busy) and completes
    rig.apply(&activate("od_calibration")).unwrap();
    let again = after_restart("oc6-c")
        .at(Duration::ZERO, expect_within(mins(5.0), calibrated_now()))
        .run_for(mins(5.0));
    again.run(&mut rig).assert_ok();
    let _ = prog;
}

// ---------------------------------------------------------------------------
// OC7: restart mid-calibration
// ---------------------------------------------------------------------------

fn crash_and_check(name: &str, wait: impl Fn(&Observation) -> bool, what: &str) {
    let base = oc(name).run_for(mins(1.0));
    let mut rig = InProcRig::for_scenario(&base);
    base.run(&mut rig).assert_ok();
    let before = step_until(&mut rig, 900.0, what, wait);
    assert!(ovar_f64(&before, "od_calibration.readings") >= 2.0);
    rig.apply(&restart_reactor(Restart::Crash)).unwrap();

    let (c_prog, prog) = progress_tap();
    let (c_shots, shots) = shots_tap();
    let after = after_restart(&format!("{name}-b"))
        .at(Duration::ZERO, always(c_prog))
        .at(Duration::ZERO, always(c_shots))
        .at(Duration::ZERO, always(script_is("od_calibration", ScriptIs::Active).or(calibrated_now())))
        .at(Duration::ZERO, expect_within(mins(10.0), calibrated_now()))
        .run_for(mins(10.0));
    after.run(&mut rig).assert_ok();
    // no double sample: the readings grow by one per measurement (4 laser shots each)
    let p: Vec<i64> = rel(&prog).into_iter().map(|x| x.1.1).collect();
    assert!(p.windows(2).all(|w| w[1] - w[0] <= 1), "readings jump: {p:?}");
    let n_shots = shots.lock().unwrap().last().unwrap().1;
    // A restart restarts the window: `thermostat.thermalized` (an export that is not persisted)
    // is false until the thermostat's next run, and the calibration starts over (see the
    // report). All the readings after the restart are fresh ones and nothing is measured twice.
    let measured = p.iter().cloned().max().unwrap() + 1; // the settling reading is counted and reset in one run
    assert!(measured >= 5, "{measured} readings after the restart (n_min 5)");
    assert!((n_shots as i64 - 4 * measured).abs() <= 4, "{n_shots} shots for {measured} readings after the restart");
}

#[test]
fn oc7_a_crash_between_readings_continues_the_window() {
    crash_and_check("oc7-crash-between-readings", |o| ovar_f64(o, "od_calibration.readings") >= 2.0 && ovar_f64(o, "stir.level") == 0.5, "2 readings, stirrer on");
}

#[test]
fn oc7_a_crash_between_settle_and_sample_takes_the_sample_once() {
    crash_and_check("oc7-crash-in-settle", |o| measuring_now(o) && ovar_f64(o, "od_calibration.readings") >= 2.0, "a measurement under way");
}

#[test]
fn oc7_the_result_survives_a_restart() {
    let base = Scenario::new("oc7-result-survives").scripts(Scripts::Std).initial_temp(30.0).set("thermostat.target", 30.0).calibrated().run_for(secs(5.0));
    let mut rig = InProcRig::for_scenario(&base);
    base.run(&mut rig).assert_ok();
    let before = rig.observe().unwrap();
    let zero = ovar_f64(&before, "od_calibration.zero");
    let at = ovar_f64(&before, "od_calibration.calibrated_at");
    assert!(zero > 1000.0 && at >= 0.0);
    rig.apply(&restart_reactor(Restart::Clean)).unwrap();
    let after = after_restart("oc7-result-survives-b")
        .at(Duration::ZERO, always(calibrated_now().and(var_eq("od_calibration.zero", zero)).and(var_eq("od_calibration.calibrated_at", at))))
        .run_for(secs(30.0));
    after.run(&mut rig).assert_ok();
}

// ---------------------------------------------------------------------------
// OC8 / OC9: ownership and a new experiment
// ---------------------------------------------------------------------------

#[test]
fn oc8_a_recalibration_while_the_cycle_runs_is_refused_and_the_cycle_is_undisturbed() {
    let base = Scenario::new("oc8-cycle-active")
        .scripts(Scripts::Std)
        .initial_temp(30.0)
        .set("thermostat.target", 30.0)
        .calibrated()
        .od(0.3)
        .active(&["cycle"])
        .run_for(mins(2.0));
    let mut rig = InProcRig::for_scenario(&base);
    base.run(&mut rig).assert_ok();
    let err = rig.apply(&activate("od_calibration")).expect_err("both own the stirrer");
    let msg = format!("{err:?}");
    assert!(msg.contains("cycle") && msg.contains("stir"), "the refusal names the owner and the resource: {msg}");
    let after = after_restart("oc8-b")
        .at(Duration::ZERO, always(script_is("cycle", ScriptIs::Active).and(script_is("od_calibration", ScriptIs::Inactive))))
        .at(Duration::ZERO, expect_within(secs(90.0), event("cycle.measured")))
        .at(secs(100.0), expect_within(secs(90.0), event("cycle.measured")))
        .run_for(mins(5.0));
    after.run(&mut rig).assert_ok();
}

#[test]
fn oc9_a_new_experiment_starts_uncalibrated_and_the_cycle_cannot_be_activated() {
    let base = Scenario::new("oc9-uncalibrated").scripts(Scripts::Std).initial_temp(30.0).run_for(secs(10.0));
    let mut rig = InProcRig::for_scenario(&base);
    base.run(&mut rig).assert_ok();
    let o = rig.observe().unwrap();
    assert_eq!(ovar(&o, "od_calibration.calibrated"), Some(Value::Bool(false)));
    assert_eq!(ovar_f64(&o, "od_calibration.calibrated_at"), -1.0);
    assert_eq!(ovar_f64(&o, "od_calibration.zero"), 0.0);
    let err = rig.apply(&activate("cycle")).expect_err("the cycle needs a calibration");
    assert!(format!("{err:?}").contains("not calibrated"), "{err:?}");
    let o = rig.observe().unwrap();
    assert!(o.reactors[0].status.scripts.iter().all(|s| s.name != "cycle" || !matches!(s.state, chibio_api::control::ScriptState::Idle)), "the cycle stays inactive");
}
