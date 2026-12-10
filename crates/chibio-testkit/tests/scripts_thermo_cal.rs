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
/// (the integral already updated by the run; `v.temp.ir` etc. of that run).
fn expected_duty(m: &Map) -> f64 {
    duty_for(m, num(m, "v.temp.ir"), true)
}

/// The formula for an IR reading `ir`; `mpc` false: without the MPC term.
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
